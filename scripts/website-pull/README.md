# Website deployment

The host that serves rusttorrent.dev pulls `website/` from `main` every 10
minutes. CI only validates the site and holds no access to the host. A merge to
`main` is live within about 11 minutes.

The host needs `curl`, `tar` (GNU), `rsync` and an existing
`/root/websites/rusttorrent`. A failed run shows only in the host's journal.

Install, or update after changing these files (as root on the host; they are not
updated automatically):

```sh
install -m 755 rusttorrent-website-pull /usr/local/sbin/
install -m 644 rusttorrent-website-pull.service rusttorrent-website-pull.timer /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now rusttorrent-website-pull.timer
```

Publish now: `systemctl start rusttorrent-website-pull.service`.
Logs: `journalctl -u rusttorrent-website-pull`.
