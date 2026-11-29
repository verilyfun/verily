# Vendored `solana_kit_leptoskit`

Upstream: <https://github.com/pina-rs/solana_kit/tree/161c269546eab4a360a1b73b81c356b6d39cc7ac/crates/solana_kit_leptoskit>
Snapshotted at: `161c269546eab4a360a1b73b81c356b6d39cc7ac`
License: Unlicense (public domain); see [`solana_kit_leptoskit/LICENSE`](solana_kit_leptoskit/LICENSE).

This is the distributable crate: `src/`, the Android Kotlin platform plugin
(`android/`), the `[package.metadata.leptoskit.runtime]` table the native hosts
register, `LICENSE`, and the integration test suite under `tests/`. Nothing
else from `pina-rs/solana_kit` is vendored.

`solana_kit_leptoskit` names `leptoskit_bridge`, `leptoskit_bridge_ffi`,
`leptoskit_native`, and `leptoskit_wasm` at exactly `=0.3.0`. The kit pins
LeptosKit 0.3.1, which those bounds reject, so Cargo would ignore the kit's
`[patch.crates-io]` entries and keep a second, crates.io copy of the bridge
beside the git revision the rest of the graph uses. This copy accepts any
compatible `0.3.x` patch instead.

Patched here, and nowhere else:

- `Cargo.toml`: `authors`, `edition`, and `license` are explicit instead of
  workspace-inherited; the `solana_kit_*` dependencies name the public
  revision above instead of a workspace entry, because the crate is not a
  member; the four `=0.3.0` LeptosKit bounds and the matching dev-dependency
  are relaxed to `0.3.0`; `publish = false` marks a path-only crate; and the
  crate carries its own `[workspace]` plus `[patch.crates-io]` so
  `cargo test --manifest-path` resolves the same LeptosKit revision the kit
  pins. Features, the Android/iOS/desktop dependency split, and
  `[package.metadata.leptoskit.runtime]` are unchanged.
- `README.md`: the paragraph that described selecting exactly `=0.3.0`
  describes the compatible `0.3.x` requirement.

`src/`, `android/`, `tests/`, and `LICENSE` are byte-identical to the snapshot.
[`rustfmt.toml`](rustfmt.toml) keeps them formatted the way upstream formats
them.

## Why it is not a workspace member

The kit lists the crate under `workspace.exclude` and depends on it by path.
Cargo locks every optional dependency of a workspace member for every target,
and this crate's unused `wallet-browser-ui` feature reaches
`solana_kit_browser`, which pins `wasm-bindgen = "=0.2.128"`. The app pins
`wasm-bindgen = "=0.2.129"` to match the LeptosKit CLI's embedded bindgen, and
Cargo cannot hold both. As a plain path dependency only activated features
resolve, which is also how the previous git dependency behaved.

Its tests therefore run from its own manifest, against the LeptosKit revision
pinned here and in `verily_kit/Cargo.toml`:

```sh
cargo test --manifest-path verily_kit/vendor/solana_kit_leptoskit/Cargo.toml \
  --features wallet-host --locked
```

`Cargo.lock` in this directory pins that test run only; the kit's
`verily_kit/Cargo.lock` is the lock for every application build.

## Dropping the vendor

Delete this directory, remove the `exclude` entry and the `vendor/` dependency
path from `verily_kit/Cargo.toml`, and return to the git dependency once a
published `solana_kit_leptoskit` accepts the LeptosKit revision the kit pins.
