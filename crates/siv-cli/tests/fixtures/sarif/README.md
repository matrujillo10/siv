# SARIF validator input for integration tests

The tests read src/schema.json from the local serde-sarif 0.8.0 source at run time.
The crate is already a locked dependency. Its crate checksum in Cargo.lock is
a053c46f18a8043570d4e32fefc4c6377f82bf29ec310a33e93f273048e3b0be.
The schema SHA-256 is af47e7b67f24efe74076621fd3a5fbe7398add9e84fe820c971219a385895cea.
The test helper searches the Cargo registry source directories. For a vendored
dependency, set SIV_TEST_SARIF_SCHEMA to the absolute path of that file.
An explicit path disables fallback. A missing or changed input fails the test.
No schema file is committed. Updating the dependency requires reviewing the
new schema, source notices and digest separately.

For a vendored build with a local Cargo source replacement already configured,
point the test process at the extracted crate. From the workspace root, for
a versioned vendor directory, run:

```sh
export SIV_TEST_SARIF_SCHEMA="$PWD/vendor/serde-sarif-0.8.0/src/schema.json"
cargo test --frozen -p siv-cli --test report_tests sarif
```

Adjust the directory to the actual vendor layout (for example,
`vendor/serde-sarif/src/schema.json` for an unversioned directory). Use the
same absolute path for the workspace tests. This variable supplies only the
validator input. An offline build still needs all locked dependencies locally.
Unset it to restore discovery under `CARGO_HOME/registry/src` or, when
`CARGO_HOME` is unset, `HOME/.cargo/registry/src`. The validator reads and
checks the file once per test process on first use.

The crate declares MIT and includes a LICENSE naming Paul Sastrasinh (2021).
The schema refers to the OASIS SARIF TC. Review its own notices separately.
The CLI emits the OASIS SARIF 2.1.0 Errata 01 URI. The digest above identifies
the test data in the crate, independently of the URI in an emitted report.

- https://docs.rs/crate/serde-sarif/0.8.0/source/
- https://github.com/oasis-tcs/sarif-spec
- https://docs.oasis-open.org/sarif/sarif/v2.1.0/sarif-v2.1.0.html
