# `infra.images_pinned`

**Container images must not float on `latest`; with `require_digest: true` they must be pinned by
digest.**

## Why

`image: app` and `image: app:latest` resolve to whatever the registry serves at pull time, so the
same manifest can run different code on two nodes or after a reschedule, and a rollback does not
bring back the previous bits. A digest (`app@sha256:...`) names the exact content, so what was
reviewed is what runs. A fixed tag (`app:1.4.2`) is better than `latest` but a registry can
re-point it.

## Parameters

| Parameter | Default | Meaning |
|---|---|---|
| `require_digest` | `false` | `false`: fail only images that float (no digest and the tag is `latest` or missing). `true`: fail every image without a digest. |

Example: `use infra.images_pinned(require_digest: true)`.

## How the verdict is decided

From the extractor facts of each `k8s.Container` (containers and init containers):

- `image_pinned`: the reference carries a digest (`@sha256:...`); a digest pins even a `latest`
  tag;
- `image_is_latest`: no digest and the tag is `latest` or absent (an absent tag means `latest`).

A container passes when `image_pinned` is true, or when `require_digest` is false and
`image_is_latest` is false.

## Fix

```yaml
image: registry.example.com/shop/api@sha256:7a2e9d4c...   # digest, optionally with the tag in front
```

## Not covered

- The digest is not validated (it may not exist in the registry) and the tag is not resolved.
- Image volumes, and images rewritten at admission time (a mutating webhook, a registry mirror,
  a policy engine that adds a digest) are not modelled: the rule judges the manifest as written.
- Whether a fixed tag is *immutable* in your registry is not knowable here; use
  `require_digest: true` when it matters.
