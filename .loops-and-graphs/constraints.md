# Loops and Graphs Constraints

Durable, append-only constraints and accepted lessons from multi-agent split-execute-verify runs in this repository. Do not delete or overwrite prior entries.

## 2026-12-23 Pack 6 pre-wire constraints

- Constraint: Worktrees have `core.hooksPath = .git/hooks` relative to the worktree root, where `.git` is a file, so git commit hooks silently do not run in worktrees.
  - Evidence: Pack 5 worktree commit ran in 3.7s with no hook output and `rust-fmt-check` failed only when run explicitly.
  - Scope: All git worktrees under this repo; always run `pre-commit run --files` explicitly and commit signed with `-S`.

- Constraint: `webauthn-rs` 0.6.x declares `rust-version = "1.89"` and is rejected by Cargo under Rust 1.85 with `resolver = "3"`. Pin `webauthn-rs = "=0.4.8"` (`default-features = false`, resolves core `0.4.9`) with `[resolver] incompatible-rust-versions = "fallback"` in `rust/.cargo/config.toml` for Rust 1.85 builds.
  - Evidence: `cargo check --workspace --all-targets` on Rust 1.85.1 failed with `webauthn-rs@0.6.3 requires rustc 1.89` and passed cleanly with `=0.4.8` plus fallback resolver.
  - Scope: Rust WebAuthn dependency selection; keep OpenSSL 3 `OPENSSL_DIR` on macOS and Wolfi `openssl-dev` (`libssl.so.4`, `libcrypto.so.4`) copied into Chainguard `glibc-dynamic` UI runtime images.

- Constraint: Never run SSH inline multiline `python3 -c` scripts through `ssh host python3 -c <script>` when the remote shell is zsh; remote sshd re-joins args without re-quoting and zsh parses newlines/quotes as shell syntax.
  - Evidence: Pack 5 first live E2E run failed with `zsh:6: parse error near 'sql,'` on all DB/plist operations until replaced by an uploaded `/tmp` helper script with stdin JSON.
  - Scope: All local-to-macOS SSH automation; upload a helper once and pipe JSON over stdin (`python3 /tmp/helper.py <op>`).

- Constraint: Rootless Podman dangling build layers accumulate on `/var/home` and can fill the filesystem to 100%.
  - Evidence: `/var/home` dropped to 1.3GB free mid-session; `podman image prune -f` reclaimed 17GB without touching tagged images or containers.
  - Scope: Local container builds on this host; run multi-stage smoke tests on an isolated `--root` under `/var/home/a/.local/share/` (never tmpfs `/tmp`) and reset ONLY that isolated root afterwards. Never run `podman system reset` without `--root`.

- Constraint: Pre-existing clippy warnings accumulate silently when CI clippy fails on an early error and stops compiling later targets.
  - Evidence: GitHub `rust-ui-checks` on `main` failed at `Storage` `too_many_arguments`; fixing that surfaced additional test-target clippy errors only visible with `--keep-going`.
  - Scope: Rust workspace changes; run `cargo clippy --keep-going --locked -p cowabunga-api -p cowabunga-ui -p cowabunga-db --all-targets` to see all lints in one pass, and add `#[allow(clippy::too_many_arguments)]` only on fixed-signature trait methods rather than weakening global lints.

- Constraint: Wave 1 parallel write sets must be pairwise disjoint and pre-wired route/state files kept read-only.
  - Evidence: Ownership proof script checked Lane 1, Lane 2, Lane 3 file sets with pairwise empty intersections before launching worktrees `lane/security`, `lane/execution`, `lane/observability-supply` off base `d27eb1ba`.
  - Scope: Pack 6 wave 1 orchestration; any lane needing a new route or Cargo dependency must request main agent pre-wire instead of editing shared files.

## 2026-12-23 Pack 6 Wave 1 lane acceptance constraints

- Constraint: A single shared `CARGO_TARGET_DIR` across parallel git worktrees at identical relative package paths overwrites crate `.rlib` artifacts because Cargo unit hashes match across worktree roots.
  - Evidence: Lane 1 tests executed stub handlers from another lane's tree (501 `{"error":"stub"}` responses) until run with isolated `CARGO_TARGET_DIR`; Lane 3 observed missing `SpanHub` methods from a stale cross-worktree rlib.
  - Scope: Any parallel multi-worktree Rust verification; use isolated per-lane target directories and run the authoritative integration test/clippy gate on ONE merged worktree with a clean dedicated target directory before accepting a wave.

- Constraint: `webauthn-rs` 0.4.8 gates `start_discoverable_authentication`/`DiscoverableAuthentication` behind non-default `preview-features` and `WebauthnBuilder::new` rejects IP-literal origins (`url::Url::domain()` None).
  - Evidence: Lane 1 rustc probe found symbols absent with `default-features = false`; IP origin rejected by builder. Lane 1 uses `start_passkey_authentication(&[])` challenge options plus strict W3C assertion checks and ring ECDSA verification via `jsonwebtoken::crypto::verify`, with `localhost`/DNS-hostname enrollment for builder paths.
  - Scope: Passkey code in `ui/src/passkey_auth.rs`; preserve manual checks (challenge, origin, rpIdHash, UP/UV flags, userHandle UUID binding, clone counter) and use localhost or DNS hostnames for Touch ID enrollment.

- Constraint: Node `app_logic.test.mjs` timing microbenchmarks (`<50ms` budgets) are flaky when run concurrently with many parallel `rustc` jobs.
  - Evidence: Both Lane 1 and Lane 3 observed `perf-w9-1` exceeding 50ms under parallel build load while passing cleanly when run idle (final merged run: 162/162 Node tests passed with 0 failures).
  - Scope: Final integration Node gate should run without concurrent heavy rustc compilation.
