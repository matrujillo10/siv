# Keep the common contracts independent

[Layer 0](../../docs/architecture.md#layer-0--common-contracts-siv-ir)
defines the IR shared by the engines. Move implementation-specific adapters
into the consuming crate. A dependency from `siv-ir` to another workspace
member violates this boundary even if the resulting graph has no cycle.
If the crate itself disappears, check the root manifest and the package
name before updating the policy. The presence check prevents a vacuous pass.
