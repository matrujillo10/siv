# SIV 0.1.1 manual release

Run **Release SIV** manually from the reviewed revision of main. Keep the
`siv-release` environment restricted to main. No cloud storage, URL secret,
signing identity or build is needed on the runner.

1. Choose `verify`, tag `v0.1.1`, with **draft** and **confirm** blank. This
   read-only job checks the product commit, tree, required CI runs, current
   main, public release state, pinned notes and manifest. It checks the tag
   if present. It cannot attest to a private draft.
2. With separate operator approval, check the local transfer ZIP against
   `manifest.json` (size, SHA-256, exactly nine unique entries, sizes and
   SHA-256 for each). Stop on any mismatch, conflicting tag or existing
   release. Stage the nine files once on GitHub as a **draft**, with the
   exact body from `notes.md`, name `SIV 0.1.1`, tag name `v0.1.1`,
   target `b328635b152078f00b2fac2e66df2c4ad7580e1a` and prerelease off.
   Keep the outer ZIP and review evidence local. Never overwrite an asset.
3. Record the draft ID and the receipt derived from the upload responses.
   Use an authenticated account with access to drafts to independently
   recompute it from the remote inventory. Replace DRAFT_ID with the
   numeric release ID. Run from the reviewed repository root.

   ```bash
   set -o pipefail
   gh api --hostname github.com repos/matrujillo10/siv/releases/DRAFT_ID |
     python3 -IB .github/release/publish.py receipt
   ```

   Require the same `ID:SHA256` from both checks. This public identifier
   binds the release and asset IDs to the pinned content, sizes, names
   and notes. It is neither a credential nor a signature. Keep credentials
   out of workflow inputs. The checks use GitHub's asset digests.
4. After explicit tag approval, create the source tag on the exact product
   commit above. Never move a tag. Recheck the draft after tagging.
5. Only with public release approval, select `publish` from main with tag
   `v0.1.1`, the receipt in **draft** and `PUBLISH v0.1.1` in **confirm**.
   Only the publish job has contents write permission. It checks the draft
   twice before a single PATCH. Do not edit the release, assets, tag or
   main concurrently. The checks and PATCH are separate API requests.
6. Verify the nine public downloads against independent local hashes.
   The tap and Pages are separate operations.

Stop on any discrepancy or interruption. Inspect GitHub before taking any
further action. A timeout or failed post-check can follow a successful
publication. Never re-run blindly, delete the release or weaken permissions.
