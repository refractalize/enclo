# New Plan

- all comms mediated through SSH
- no mounts
- no wayland
- nvidia
- nested podman
- ssh forwarding
- secret proxy through ssh fowarding
- systemd
- aws proxy
- neovim ssh access

# Plan: download missing target client builds

Today a target whose architecture has no installed build fails at startup. Later,
fetch the missing build instead:

- Versioned cache: `targets/<enclo-version>/<triple>/` (or one cache directory
  with a version manifest), so builds from another enclo version are never used.
- Lookup order: builds installed with enclo, then the cache, then a download from
  the GitHub release for the exact `CARGO_PKG_VERSION`. Only tagged release
  builds download; development builds never do.
- Verify a checksum or signature before marking a download executable.
- Write atomically into a private 0700 cache directory, safe when two downloads
  run at once.
- Offline or failed downloads give a clear error naming the asset URL and the
  cache path.
- CI publishes every supported triple with checksums.
