use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use crate::Magnet;
use anyhow::{Context, bail};
use librtbit_core::{spawn_utils::spawn, torrent_metainfo::torrent_from_bytes};
use notify::Watcher;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tracing::{debug, debug_span, error, trace, warn};
use walkdir::WalkDir;

use crate::session::{WatchFileAction, WatchFolder};
use crate::{AddTorrent, AddTorrentOptions, AddTorrentResponse, Session};
use tokio_util::sync::CancellationToken;

struct ThreadCancelEvent {
    mutex: parking_lot::Mutex<bool>,
    condvar: parking_lot::Condvar,
}

impl ThreadCancelEvent {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            mutex: parking_lot::Mutex::new(false),
            condvar: parking_lot::Condvar::new(),
        })
    }

    fn cancel(&self) {
        let mut g = self.mutex.lock();
        *g = true;
        self.condvar.notify_all();
    }

    fn wait_until_cancelled(&self) {
        let mut g = self.mutex.lock();
        while !*g {
            self.condvar.wait(&mut g);
        }
    }
}

async fn watch_adder(
    session_w: Weak<Session>,
    folder: WatchFolder,
    mut rx: UnboundedReceiver<(AddTorrent<'static>, PathBuf)>,
) {
    async fn add_one(
        session_w: &Weak<Session>,
        folder: &WatchFolder,
        add_torrent: AddTorrent<'static>,
        path: PathBuf,
    ) -> anyhow::Result<()> {
        let session = match session_w.upgrade() {
            Some(s) => s,
            None => return Ok(()),
        };
        let res = session
            .add_torrent(add_torrent, Some(watch_add_options(folder)))
            .await
            .with_context(|| format!("error adding torrent from {path:?}"))?;
        match res {
            AddTorrentResponse::Added(_, _) => {}
            AddTorrentResponse::AlreadyManaged(_, _) => {
                debug!(?path, "already managed");
            }
            AddTorrentResponse::ListOnly(..) => bail!("bug: unexpected list only"),
        }
        apply_file_action(&path, folder.after_add);
        Ok(())
    }

    while let Some((add_torrent, path)) = rx.recv().await {
        if let Err(e) = add_one(&session_w, &folder, add_torrent, path).await {
            warn!("error adding torrent: {e:#}");
        }
    }
}

/// The add options a watch folder's settings stand for.
pub(crate) fn watch_add_options(folder: &WatchFolder) -> AddTorrentOptions {
    AddTorrentOptions {
        overwrite: true,
        paused: folder.start_paused,
        category: folder.category.clone(),
        output_folder_root: folder.save_path.clone(),
        tags: folder.tags.clone(),
        ..Default::default()
    }
}

/// Delete or rename an added file, as the folder asks. Failures are logged.
pub(crate) fn apply_file_action(path: &Path, action: WatchFileAction) {
    let res = match action {
        WatchFileAction::Keep => return,
        WatchFileAction::Delete => std::fs::remove_file(path),
        WatchFileAction::Rename => {
            let mut target = path.as_os_str().to_owned();
            target.push(".added");
            std::fs::rename(path, PathBuf::from(target))
        }
    };
    match res {
        Ok(()) => debug!(?path, ?action, "handled added file"),
        // A second event for the same file can arrive after it was handled.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!(?path, "error handling added file: {e:#}"),
    }
}

fn watch_thread(
    folder: PathBuf,
    tx: UnboundedSender<(AddTorrent<'static>, PathBuf)>,
    cancel_event: &ThreadCancelEvent,
) -> anyhow::Result<()> {
    fn read_and_validate_magnet(path: &Path) -> anyhow::Result<AddTorrent<'static>> {
        let mut url = String::new();
        std::fs::File::open(path)
            .context("error opening")?
            .read_to_string(&mut url)
            .context("error reading")?;
        debug!("validating {url}");
        Magnet::parse(&url)?;
        Ok(AddTorrent::Url(url.into()))
    }

    fn read_and_validate_torrent(path: &Path) -> anyhow::Result<AddTorrent<'static>> {
        let mut buf = Vec::new();
        std::fs::File::open(path)
            .context("error opening")?
            .read_to_end(&mut buf)
            .context("error reading")?;
        torrent_from_bytes(&buf).context("invalid .torrent file")?;
        Ok(AddTorrent::from_bytes(buf))
    }

    fn watch_cb(
        ev: notify::Result<notify::Event>,
        tx: &UnboundedSender<(AddTorrent<'static>, PathBuf)>,
    ) -> anyhow::Result<()> {
        trace!(event=?ev, "watch event");
        let ev = ev.context("error event")?;
        match ev.kind {
            notify::EventKind::Create(_) | notify::EventKind::Modify(_) => {}
            other => {
                debug!(kind=?other, paths=?ev.paths, "ignoring event");
                return Ok(());
            }
        }

        ev.paths
            .iter()
            .filter_map(|path| match path.extension().and_then(|e| e.to_str())? {
                "torrent" => match read_and_validate_torrent(path) {
                    Ok(add_torrent) => Some((add_torrent, path)),
                    Err(e) => {
                        warn!(?path, "torrent file invalid: {e:#}");
                        None
                    }
                },
                "magnet" => match read_and_validate_magnet(path) {
                    Ok(add_torrent) => Some((add_torrent, path)),
                    Err(e) => {
                        warn!(?path, "magnet file invalid: {e:#}");
                        None
                    }
                },
                _ => {
                    trace!(?path, "ignoring path");
                    None
                }
            })
            .for_each(|(add_torrent, path)| {
                if let Err(e) = tx.send((add_torrent, path.to_owned())) {
                    error!("watch thread couldn't send message: {e:#}");
                }
            });

        Ok(())
    }

    for entry in WalkDir::new(&folder)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter(|e| {
            matches!(
                e.path().extension().and_then(|e| e.to_str()),
                Some("torrent" | "magnet")
            )
        })
    {
        let is_magnet = entry.path().extension().and_then(|e| e.to_str()) == Some("magnet");
        let read = if is_magnet {
            read_and_validate_magnet(entry.path())
        } else {
            read_and_validate_torrent(entry.path())
        };
        let t = match read {
            Ok(t) => t,
            Err(e) => {
                warn!(path=?entry.path(), "error validating torrent: {e:#}");
                continue;
            }
        };
        if tx.send((t, entry.path().to_owned())).is_err() {
            debug!(?folder, "watcher thread done");
            return Ok(());
        }
    }

    let mut watcher = notify::recommended_watcher(move |ev| {
        if let Err(e) = watch_cb(ev, &tx) {
            warn!("error processing watch event: {e:#}");
        }
    })
    .context("error creating watcher")?;
    watcher
        .watch(&folder, notify::RecursiveMode::Recursive)
        .context("error watching")?;
    cancel_event.wait_until_cancelled();
    debug!(?folder, "watcher thread done");
    Ok(())
}

impl Session {
    /// Watch one folder until `cancel` fires (or the session stops), adding
    /// what appears in it with the folder's options.
    pub(crate) fn spawn_watch_folder(
        self: &Arc<Self>,
        folder: WatchFolder,
        cancel: CancellationToken,
    ) {
        let watch_folder = folder.path.clone();
        let session_w = Arc::downgrade(self);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let adder_cancel = cancel.clone();
        self.spawn(
            debug_span!("watch_adder", ?watch_folder),
            "watch_adder",
            async move {
                tokio::select! {
                    _ = watch_adder(session_w, folder, rx) => {},
                    _ = adder_cancel.cancelled() => {},
                }
                Ok(())
            },
        );

        let cancel_event = ThreadCancelEvent::new();
        let cancel_event_2 = cancel_event.clone();
        spawn(
            debug_span!("watch_cancel", ?watch_folder),
            "watch_cancel",
            async move {
                cancel.cancelled().await;
                trace!("canceling watcher");
                cancel_event.cancel();
                Ok::<_, &'static str>(())
            },
        );

        let session_span = self.rs();
        std::thread::spawn(move || {
            let span = debug_span!(parent: session_span, "watcher", folder=?watch_folder);
            span.in_scope(move || {
                if let Err(e) = watch_thread(watch_folder, tx, &cancel_event_2) {
                    error!("error in watcher thread: {e:#}");
                }
            })
        });
    }
}
