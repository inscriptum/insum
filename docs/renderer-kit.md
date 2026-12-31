# Renderer kit

Install the self-contained renderer separately from the CLI:

```sh
insum install render-kit
insum install render-kit 0.22.1  # optional exact version
insum export html notebook.um site
```

The default is pinned in the CLI to `@insum/render-kit@0.22.1` and its
SHA-512 npm integrity. CI tests the same pin. An explicitly selected exact
version obtains its integrity from the npm registry; ranges and `latest` are
not accepted. Installation fetches only the npm registry over HTTPS, verifies
the tarball, paths, manifest, checksums, schema, contracts, CSS SRI and Node
compatibility, then exercises the migrations and renderer before publishing
the kit. It does not invoke npm, package scripts, or build sources.

Kits are stored in `~/.insum/render-kit` (`%USERPROFILE%\.insum\render-kit`
on Windows); `INSUM_RENDER_KIT_DIR` overrides this directory. A new kit is
prepared in isolation and activated by an atomic pointer update; interrupted
updates leave the previous active kit in place. If no separate kit is
installed, the older `renderer/` beside the executable remains usable.

The CLI installer does not download a kit. Export uses only the locally
installed kit and schema, and does not contact npm. The resulting HTML uses
pinned CDN resources for CSS and Mermaid; browser network access is needed
for those resources. The kit's manifest records Node requirements, dependencies
and licenses. Older documents are currently rendered without migration and
reported in `legacy_pages_without_migration`.
