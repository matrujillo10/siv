# Catch a Go test that nobody runs

A test in `helpers.go` can compile and still be absent from `go test -list`.
The [rule](policy/files.siv) requires a visible `*_test.go` filename for a
top-level test, benchmark, fuzz target or `TestMain`. It follows Go's
[filename selection](https://github.com/golang/go/blob/2bab7dd73239631ce4e03c3bc847163ac9c931e9/src/go/build/build.go#L906-L948)
and [entry point conventions](https://github.com/golang/go/blob/2bab7dd73239631ce4e03c3bc847163ac9c931e9/src/cmd/go/internal/load/test.go#L702-L758).
A shared helper such as [`CheckQueue`](fixture/helpers.go) can still import
`testing` in an ordinary Go file.

## Try the local example

Use the [source CLI](../../README.md#select-the-source-cli), Z3, Python 3.12
and Go 1.20+ on PATH.
For the pinned sources we used Go 1.26.12. From the SIV repository root run

```sh
python3 examples/field/survey/run.py go
```

The [driver](case.py) appends a deliberately failing test to a temporary copy
of `helpers.go`. Go lists only `TestQueue`. Renaming the edited file to
`helpers_test.go` makes `TestUnlisted` appear too. The driver verifies both
lists independently with Go, then checks SIV on the original and edited
fixture. Expect one finding at `source/helpers.go:9` and a clean result
after restoring the file.

## Replay the pinned sources

```sh
python3 examples/field/survey/run.py go --repo prometheus/prometheus
python3 examples/field/survey/run.py go --all --json
```

The eight snapshots contain **35,815 matching declarations in 25,341 selected
Go files**. All passed. Each row links to an existing test and the helper
where the driver adds `TestUnlisted` in a disposable copy. Each edit caused
one finding. Repeating without the cache produced the same result. Only
the local example and the extractor are compiled.

| Pinned source | Go files | Entries checked | Example from edited file |
|---|---:|---:|---|
| [containerd](https://github.com/containerd/containerd/blob/304ee0bcce0dbba6dde8ac632e985b05bdd71a44/api/runtime/bootstrap/v1/helpers_test.go#L27) | 1,504 | 1,552 | [DumpDir](https://github.com/containerd/containerd/blob/304ee0bcce0dbba6dde8ac632e985b05bdd71a44/pkg/testutil/helpers.go#L57) |
| [etcd](https://github.com/etcd-io/etcd/blob/ebc79446e22b1771bc940bc5833cb7f5ecf01383/api/version/version_test.go#L24) | 1,097 | 1,765 | [AssertNil](https://github.com/etcd-io/etcd/blob/ebc79446e22b1771bc940bc5833cb7f5ecf01383/client/pkg/testutil/assert.go#L25) |
| [Hugo](https://github.com/gohugoio/hugo/blob/d423ec6a193aeee28215aeec1f475841c80a5318/bufferpool/bufpool_test.go#L22) | 978 | 2,367 | [CreateTempDir](https://github.com/gohugoio/hugo/blob/d423ec6a193aeee28215aeec1f475841c80a5318/htesting/test_helpers.go#L49) |
| [Loki](https://github.com/grafana/loki/blob/49cc52b0b7befa0cfe660dafc47edb05f843e831/clients/cmd/docker-driver/config_test.go#L26) | 2,733 | 5,668 | [Poll](https://github.com/grafana/loki/blob/49cc52b0b7befa0cfe660dafc47edb05f843e831/pkg/util/test/poll.go#L10) |
| [Kubernetes](https://github.com/kubernetes/kubernetes/blob/3d1b70f3f7e760cedf88d855849d48dfcde72bcf/pkg/apis/core/taint_test.go#L21) | 13,904 | 15,465 | [AssertShortNames](https://github.com/kubernetes/kubernetes/blob/3d1b70f3f7e760cedf88d855849d48dfcde72bcf/pkg/registry/registrytest/shortNamesProvider.go#L26) |
| [Moby](https://github.com/moby/moby/blob/21e3f5ed3f80b7a60086050a725a130227d4bffc/api/scripts/swagger-spec/main_test.go#L9) | 2,383 | 2,938 | [StartSpan](https://github.com/moby/moby/blob/21e3f5ed3f80b7a60086050a725a130227d4bffc/internal/testutil/helpers.go#L95) |
| [OpenTofu](https://github.com/opentofu/opentofu/blob/bccaba5683f568cbf3f821d05606c2e945e2be6d/cmd/tofu/main_test.go#L18) | 1,948 | 3,460 | [TestBackendConfig](https://github.com/opentofu/opentofu/blob/bccaba5683f568cbf3f821d05606c2e945e2be6d/internal/backend/testing.go#L87) |
| [Prometheus](https://github.com/prometheus/prometheus/blob/62fc2b1837608d83053f563e3159e87fc01ddba9/cmd/prometheus/features_test.go#L37) | 794 | 2,600 | [TolerantVerifyLeak](https://github.com/prometheus/prometheus/blob/62fc2b1837608d83053f563e3159e87fc01ddba9/util/testutil/testing.go#L33) |

## What counts

The driver selects regular `.go` files except below `vendor`, `_vendor`,
`third_party`, `node_modules` and `testdata`. It retains generated sources,
nested modules and all build tags. The [extractor](extractor/main.go) parses
imports with `go/parser`, then parses declarations in files importing
`testing` directly, including named and dot imports. It records top-level,
non-generic functions with one explicit pointer parameter (`T`, `B`, `F` or
`M`) and no results. The name must match that parameter's convention.
For example, OpenTofu's `TestBackendConfig` takes several arguments, and
Prometheus's `TolerantVerifyLeak` takes `*testing.M` but has a helper name.

File paths and function names identify declarations. Build selection, type
aliases, methods, examples, subtests and actual execution are outside the
check. An exported helper with a test signature can trigger the rule.
[Check caller intent](policy/files.md) before moving or renaming one.
