# Keep the common contracts independent

[Layer 0](../../docs/architecture.md#layer-0--common-contracts-siv-ir)
defines the IR shared by the engines. Move implementation-specific adapters
into the consuming crate. A dependency from `siv-ir` to another workspace
member violates this boundary even if the resulting graph has no cycle.
If the crate itself disappears, check the root manifest and the package
name before updating the policy. The presence check prevents a vacuous pass.

## Share the extractor contract

The Rust extractors named `siv-extract-*` depend directly on
[the SDK](../../stdlib/sdk). It reads extraction requests and emits typed
facts through a common implementation. The policy checks the direct Cargo
edge, including renamed dependencies. A missing edge means that changes to
the shared request and response contracts may bypass this extractor.
The graph cannot establish that a particular code path calls the SDK.
