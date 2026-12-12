use std::path::{Component, Path, PathBuf};

use anyhow::{Context, bail};
use tracing::{debug, info, warn};

const ARCHIVE_EXTENSIONS: &[&str] = &["zip", "tar", "tar.gz", "tgz"];

const MAX_TOTAL_EXTRACTED_BYTES: u64 = 50 * 1024 * 1024 * 1024; // 50 GiB
const MAX_ENTRY_COUNT: usize = 100_000;

fn has_archive_extension(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    for ext in ARCHIVE_EXTENSIONS {
        if name.ends_with(&format!(".{ext}")) {
            return Some(ext);
        }
    }
    None
}

fn safe_entry_path(raw: &Path, dest_root: &Path) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::Normal(c) => {
                let s = c.to_string_lossy();
                if s.contains('\\') || s.contains('\0') {
                    return Err(format!("entry contains forbidden characters: {s}"));
                }
                out.push(c);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(format!("path traversal (..): {}", raw.display()));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("absolute path: {}", raw.display()));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err("empty entry path".to_owned());
    }
    let full = dest_root.join(&out);
    if !full.starts_with(dest_root) {
        return Err(format!(
            "resolved path escapes destination: {}",
            full.display()
        ));
    }
    Ok(full)
}

fn extract_zip(archive_path: &Path, dest: &Path) -> anyhow::Result<usize> {
    let file = std::fs::File::open(archive_path)
        .with_context(|| format!("open {}", archive_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("read zip {}", archive_path.display()))?;
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let raw_name = entry.enclosed_name().map(|p| p.to_path_buf());
        let Some(raw_name) = raw_name else {
            warn!(index = i, "zip: skipping entry with no safe name");
            continue;
        };
        if entry.is_symlink() {
            warn!(path = %raw_name.display(), "zip: skipping symlink entry");
            continue;
        }
        let target = match safe_entry_path(&raw_name, dest) {
            Ok(t) => t,
            Err(reason) => {
                warn!(path = %raw_name.display(), reason, "zip: skipping unsafe entry");
                continue;
            }
        };
        if count >= MAX_ENTRY_COUNT {
            bail!("zip has more than {MAX_ENTRY_COUNT} entries, aborting");
        }
        if entry.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if target.exists() {
                debug!(path = %target.display(), "zip: skipping existing file");
                continue;
            }
            let mut out = std::fs::File::create(&target)?;
            let written = std::io::copy(&mut entry, &mut out)?;
            total_bytes += written;
            if total_bytes > MAX_TOTAL_EXTRACTED_BYTES {
                bail!("zip extraction exceeded {MAX_TOTAL_EXTRACTED_BYTES} bytes, aborting");
            }
            count += 1;
        }
    }
    Ok(count)
}

fn extract_tar_inner<R: std::io::Read>(reader: R, dest: &Path) -> anyhow::Result<usize> {
    let mut archive = tar::Archive::new(reader);
    archive.set_overwrite(false);
    let mut count = 0usize;
    let mut total_bytes = 0u64;
    for entry_result in archive.entries()? {
        let mut entry = entry_result?;
        let raw_path = entry.path()?.into_owned();
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            warn!(path = %raw_path.display(), "tar: skipping link entry");
            continue;
        }
        let target = match safe_entry_path(&raw_path, dest) {
            Ok(t) => t,
            Err(reason) => {
                warn!(path = %raw_path.display(), reason, "tar: skipping unsafe entry");
                continue;
            }
        };
        if count >= MAX_ENTRY_COUNT {
            bail!("tar has more than {MAX_ENTRY_COUNT} entries, aborting");
        }
        if entry_type.is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if entry_type.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if target.exists() {
                debug!(path = %target.display(), "tar: skipping existing file");
                continue;
            }
            let mut out = std::fs::File::create(&target)?;
            let written = std::io::copy(&mut entry, &mut out)?;
            total_bytes += written;
            if total_bytes > MAX_TOTAL_EXTRACTED_BYTES {
                bail!("tar extraction exceeded {MAX_TOTAL_EXTRACTED_BYTES} bytes, aborting");
            }
            count += 1;
        }
    }
    Ok(count)
}

fn extract_tar_gz(archive_path: &Path, dest: &Path) -> anyhow::Result<usize> {
    let file = std::fs::File::open(archive_path)
        .with_context(|| format!("open {}", archive_path.display()))?;
    if is_gzipped(archive_path) {
        extract_tar_inner(flate2::read::GzDecoder::new(file), dest)
    } else {
        extract_tar_inner(file, dest)
    }
}

fn is_gzipped(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

pub(crate) async fn extract_archives_in_folder(folder: PathBuf, to_subfolder: bool) -> usize {
    tokio::task::spawn_blocking(move || extract_archives_blocking(&folder, to_subfolder))
        .await
        .unwrap_or_else(|e| {
            warn!("extract task panicked: {e}");
            0
        })
}

fn extract_archives_blocking(folder: &Path, to_subfolder: bool) -> usize {
    let mut total_extracted = 0usize;
    let entries = match std::fs::read_dir(folder) {
        Ok(e) => e,
        Err(e) => {
            warn!(path = %folder.display(), "cannot read folder for extraction: {e}");
            return 0;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = has_archive_extension(&path) else {
            continue;
        };
        let dest = if to_subfolder {
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "extracted".to_owned());
            let stem = if stem.ends_with(".tar") {
                stem.strip_suffix(".tar").unwrap_or(&stem).to_owned()
            } else {
                stem
            };
            folder.join(stem)
        } else {
            folder.to_path_buf()
        };
        if to_subfolder && std::fs::create_dir_all(&dest).is_err() {
            warn!(path = %dest.display(), "cannot create extraction subfolder");
            continue;
        }
        info!(archive = %path.display(), dest = %dest.display(), "extracting archive");
        let result = match ext {
            "zip" => extract_zip(&path, &dest),
            "tar" | "tar.gz" | "tgz" => extract_tar_gz(&path, &dest),
            _ => continue,
        };
        match result {
            Ok(count) => {
                info!(archive = %path.display(), count, "extraction complete");
                total_extracted += count;
            }
            Err(e) => {
                warn!(archive = %path.display(), "extraction failed: {e:#}");
            }
        }
    }
    total_extracted
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn safe_entry_rejects_traversal() {
        let dest = PathBuf::from("/tmp/safe");
        assert!(safe_entry_path(Path::new("../evil"), &dest).is_err());
        assert!(safe_entry_path(Path::new("/etc/passwd"), &dest).is_err());
        assert!(safe_entry_path(Path::new("foo/../../etc/passwd"), &dest).is_err());
        assert!(safe_entry_path(Path::new("ok/file.txt"), &dest).is_ok());
        assert!(safe_entry_path(Path::new("file.txt"), &dest).is_ok());
    }

    #[test]
    fn safe_entry_rejects_empty() {
        let dest = PathBuf::from("/tmp/safe");
        assert!(safe_entry_path(Path::new(""), &dest).is_err());
        assert!(safe_entry_path(Path::new("."), &dest).is_err());
    }

    #[test]
    fn has_archive_extension_detects_all_types() {
        assert_eq!(has_archive_extension(Path::new("foo.zip")), Some("zip"));
        assert_eq!(has_archive_extension(Path::new("foo.tar")), Some("tar"));
        assert_eq!(
            has_archive_extension(Path::new("foo.tar.gz")),
            Some("tar.gz")
        );
        assert_eq!(has_archive_extension(Path::new("foo.tgz")), Some("tgz"));
        assert_eq!(has_archive_extension(Path::new("foo.txt")), None);
        assert_eq!(has_archive_extension(Path::new("foo.ZIP")), Some("zip"));
    }

    fn create_test_zip(dir: &Path, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let zip_path = dir.join(name);
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (fname, content) in files {
            writer
                .start_file::<_, ()>(*fname, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap();
        zip_path
    }

    #[test]
    fn zip_extraction_works() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = create_test_zip(
            dir.path(),
            "test.zip",
            &[("hello.txt", b"hello world"), ("sub/nested.txt", b"nested")],
        );
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let count = extract_zip(&zip_path, &dest).unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            std::fs::read_to_string(dest.join("hello.txt")).unwrap(),
            "hello world"
        );
        assert_eq!(
            std::fs::read_to_string(dest.join("sub/nested.txt")).unwrap(),
            "nested"
        );
    }

    #[test]
    fn zip_rejects_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("evil.zip");
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file::<_, ()>("../escape.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"evil").unwrap();
        writer.finish().unwrap();

        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let count = extract_zip(&zip_path, &dest).unwrap();
        assert_eq!(count, 0, "traversal entry must be skipped");
        assert!(!dir.path().join("escape.txt").exists());
    }

    fn create_test_tar_gz(dir: &Path, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let tar_path = dir.join(name);
        let file = std::fs::File::create(&tar_path).unwrap();
        let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        for (fname, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, *fname, &content[..])
                .unwrap();
        }
        builder.finish().unwrap();
        tar_path
    }

    #[test]
    fn tar_gz_extraction_works() {
        let dir = tempfile::tempdir().unwrap();
        let archive = create_test_tar_gz(
            dir.path(),
            "test.tar.gz",
            &[("readme.txt", b"hello"), ("docs/guide.txt", b"guide")],
        );
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let count = extract_tar_gz(&archive, &dest).unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            std::fs::read_to_string(dest.join("readme.txt")).unwrap(),
            "hello"
        );
    }

    #[test]
    fn tar_rejects_path_traversal() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let tar_path = dir.path().join("evil.tar");

        // Build a tar with `../evil.txt` by writing the header bytes directly,
        // because tar::Builder::append_data rejects `..` paths.
        let mut buf = vec![0u8; 512 * 4]; // header + data + two end-of-archive blocks
        let name = b"../evil.txt";
        buf[..name.len()].copy_from_slice(name);
        // mode field at offset 100
        buf[100..107].copy_from_slice(b"0000644");
        // size field at offset 124 (octal "4")
        buf[124..135].copy_from_slice(b"00000000004");
        // typeflag at offset 156: '0' = regular file
        buf[156] = b'0';
        // magic at offset 257
        buf[257..263].copy_from_slice(b"ustar\0");
        // version at offset 263
        buf[263..265].copy_from_slice(b"00");
        // Compute checksum
        let cksum: u32 = buf[..512].iter().map(|&b| b as u32).sum::<u32>() + 256; // treat cksum field as spaces
        let cksum_str = format!("{cksum:06o}\0 ");
        buf[148..156].copy_from_slice(cksum_str.as_bytes());
        // Data block at offset 512
        buf[512..516].copy_from_slice(b"evil");
        std::fs::File::create(&tar_path)
            .unwrap()
            .write_all(&buf)
            .unwrap();

        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let count = extract_tar_gz(&tar_path, &dest).unwrap();
        assert_eq!(count, 0, "traversal entry must be skipped");
        assert!(!dir.path().join("evil.txt").exists());
    }

    #[tokio::test]
    async fn extract_archives_in_folder_finds_and_extracts() {
        let dir = tempfile::tempdir().unwrap();
        create_test_zip(
            dir.path(),
            "bundle.zip",
            &[("a.txt", b"aaa"), ("b.txt", b"bbb")],
        );
        create_test_tar_gz(dir.path(), "data.tar.gz", &[("c.txt", b"ccc")]);
        let count = extract_archives_in_folder(dir.path().to_path_buf(), false).await;
        assert_eq!(count, 3);
        assert!(dir.path().join("a.txt").exists());
        assert!(dir.path().join("c.txt").exists());
    }

    #[tokio::test]
    async fn extract_to_subfolder_creates_named_dirs() {
        let dir = tempfile::tempdir().unwrap();
        create_test_zip(dir.path(), "bundle.zip", &[("file.txt", b"data")]);
        let count = extract_archives_in_folder(dir.path().to_path_buf(), true).await;
        assert_eq!(count, 1);
        assert!(dir.path().join("bundle/file.txt").exists());
    }

    #[tokio::test]
    async fn tar_gz_subfolder_strips_tar_suffix() {
        let dir = tempfile::tempdir().unwrap();
        create_test_tar_gz(dir.path(), "data.tar.gz", &[("x.txt", b"x")]);
        let count = extract_archives_in_folder(dir.path().to_path_buf(), true).await;
        assert_eq!(count, 1);
        assert!(dir.path().join("data/x.txt").exists());
    }

    #[test]
    fn zip_does_not_overwrite_existing() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("hello.txt"), "original").unwrap();
        create_test_zip(dir.path(), "test.zip", &[("hello.txt", b"overwritten")]);
        let count = extract_zip(&dir.path().join("test.zip"), &dest).unwrap();
        assert_eq!(count, 0);
        assert_eq!(
            std::fs::read_to_string(dest.join("hello.txt")).unwrap(),
            "original"
        );
    }
}
