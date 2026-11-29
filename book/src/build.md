# Build from source

You need Rust 1.85 or newer ([rustup](https://rustup.rs)).

```sh
git clone https://github.com/DiverOfDark/task-center
cd task-center
cargo build --release
./target/release/task-center
```

Useful options:

| Command | What it does |
|---|---|
| `task-center --self-test` | Runs every data reader and the actions without a window and prints what it found. |
| `task-center --version` | Prints the version. |
| `task-center --update` | Updates the AppImage it was started from. |

## AppImage

```sh
packaging/build-appimage.sh                 # dist/Task_Center-<arch>.AppImage
```

The script needs `curl` and `desktop-file-validate` (package `desktop-file-utils`); with
`zsyncmake` (package `zsync`) it also writes the `.zsync` file for delta updates. It downloads
appimagetool into `target/`.

## Releases

GitHub Actions builds the x86_64 and aarch64 AppImages on Ubuntu 22.04, so they run on every
system with that glibc or newer. Pushing a tag `vX.Y.Z` that matches the version in
`Cargo.toml` publishes a release; running the *Release* workflow by hand builds the AppImages
without publishing. This site is the `book/` folder, an [mdBook](https://rust-lang.github.io/mdBook/).
