# rusttorrent.dev website

This directory is the canonical source for the static website served at
[rusttorrent.dev](https://rusttorrent.dev). It was imported from the former
standalone website repository as a Git subtree, following the monorepo layout
used by rustnzbd.

## Development

Serve this directory with any static HTTP server, for example:

```sh
python3 -m http.server --directory website 8080
```

The interactive demo is a tracked production build under `website/demo/`.

Run the same structural check used by CI from the repository root:

```sh
ci/tasks/website-check
```

## Deployment

The web host pulls `website/` from `main` every 10 minutes; see
[scripts/website-pull](../scripts/website-pull/README.md). The GitHub Actions
website workflow only validates the site's entry points and local assets.

Application releases are published through the project's GitHub Releases page
and remain separate from this static site deployment.
