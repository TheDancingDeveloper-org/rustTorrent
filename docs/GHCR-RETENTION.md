# GHCR retention

`.github/workflows/ghcr-retention.yml` cleans up untagged versions of the
`rusttorrent` container package. It keeps every tagged version, every manifest
a tagged image references, and the 20 newest untagged versions.

The workflow runs only on manual dispatch. It defaults to a dry run that lists
the versions it would delete in the job log; dispatch it again with
`apply=true` to delete them.
