# Third-party notices

## ntgcalls 4.0.0-beta07

RustGram uses [ntgcalls](https://github.com/pytgcalls/ntgcalls) for Telegram call media transport.

- License: LGPL-3.0-only.
- Distribution: the `ntgcalls-sys` build script downloads the upstream prebuilt static libraries for Windows x86_64 from the ntgcalls GitHub release on the first native build. The build therefore requires network access unless `NTGCALLS_LIB_DIR` points at a vendored copy.
- Compliance: a distributed binary that statically links ntgcalls must be accompanied by the LGPL text, a notice of the use, and the means to relink the application against a modified ntgcalls (for example, the object files or a dynamic-link option). The repository does not yet ship those relink artifacts; release packaging must add them or switch to `NTGCALLS_DYLIB` with a shared library.
- Source: https://github.com/pytgcalls/ntgcalls

## Bundled frontend assets

Noto Emoji, Lottie Web, and Emoji Mart notices are emitted as `media-licenses.txt` in the frontend distribution.
