# SIV 0.1.1

Prebuilt tools for Apple Silicon and Debian 12 amd64. Each package includes the SIV CLI, the SQL, Kubernetes and SCIP extractors, and 101 resources. No Rust toolchain or source checkout is needed. Back up your projects, check for command name conflicts, and keep the four executables together.

## macOS on Apple Silicon

Download the ZIP and its matching .sha256 file into a new folder. Compare the digest with a trusted release record and verify before extracting.

```sh
shasum -a 256 -c siv-0.1.1-aarch64-apple-darwin.zip.sha256
```

Only after a successful check, extract with Archive Utility and follow INSTALL-macos.md. Apple accepted the archive for notarization. The four commands carry Developer ID signatures. Plan for Internet access on first use. First use on an offline Mac has not been verified.

## Debian 12 amd64

Use the local file on a compatible amd64 installation with libc6 2.36+ and libgcc-s1 12.2.0+. Download the .deb and its .sha256 file together and compare the expected digest with a separately trusted record.

```sh
sha256sum -c sivlang_0.1.1-1_amd64.deb.sha256
```

Stop on a mismatch. Review the changes proposed by APT before confirming.

```sh
sudo apt install ./sivlang_0.1.1-1_amd64.deb &&
  (cd /usr/lib/siv && sha256sum -c FILES.sha256) &&
  /usr/bin/siv --version
```

See INSTALL-debian.md for the SQL example and removal. This channel uses a local package. There is no SIV APT repository to enable.

## Optional tools and upgrades

Use Python 3.10 or later for the Python examples and an external Z3 for SMT verification. Check the interpreter version even if doctor locates Python. Use trusted paths for custom extractors. Copy examples to a writable directory. Findings in the supplied training examples are intentional. Exit 1 indicates findings, while exit 3 indicates a technical error.

Expect a refresh of cached facts. After upgrading to the new CLI, re-run `siv certify` for custom backends. The original 0.1.1 binaries shipped before the command split. On Apple Silicon the WASM engine uses Pulley and a separate certification format. Keep the WASM cache private.

## Provenance and test coverage

Use the platform source archive and BUILD.txt for each build. The Debian package was built from [75e29b3](https://github.com/matrujillo10/siv/commit/75e29b33f5050dbebbfbcd385084f2405f285b28), tree `18749cc3c70e0ce489edcc68d231821af8fa7e9d`. The Apple Silicon CLI was built from [e4d49b7](https://github.com/matrujillo10/siv/commit/e4d49b7e413cefaa65bb3733fcaf125ee168b04b), tree `c9d9185fd758c9893eaf05d0861ba703bfbf5dbc`. Its three extractors were retained from the preceding 0.1.1 build and signed with the CLI. Both trees use the same Cargo.lock. The macOS change affects the runner and its tests.

The macOS installation and removal test used a local formula and a temporary Homebrew prefix on macOS 26.6.2. We also ran the proposed tap formula’s install and test methods with the verified ZIP in a local cache. The four commands also reported their versions under synthetic quarantine on the development Mac. Debian 12.15 was tested under amd64 emulation on Apple Silicon. Native x86_64 hardware, musl and other distributions were not tested. Some solver startup failures on emulated Linux returned technical exit 3 with a generic process error. Check the path and permissions of Z3 if this occurs.
