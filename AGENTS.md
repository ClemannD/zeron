# Agent notes for this fork

This is a personal fork of `zeronsh/zeron` (`upstream`; `origin` is
`ClemannD/zeron`). It runs **its own backend** on the owner's own accounts. It
does not use upstream's infrastructure (edge.zeron.sh, WorkOS, upstream's
Cloudflare account). Read `docs/self-host.md` before touching `edge/`,
deploys, auth, or the app's edge settings.

## The self-hosted backend

| Piece | Where |
| --- | --- |
| Edge Worker `zeron-edge` (sync, relays, R2, Cloud control plane, **auth**) | https://zeron.clemann.app |
| Vault Worker `zeron-vault` (service binding only, no URL) | same account |
| Cloudflare account | `27f9550dae9ea2ae400dff7b77cc052f` |
| DNS zone | `clemann.app`, on Cloudflare (registered via DigitalOcean) |
| R2 buckets | `zeron-blobs`, `zeron-releases` |
| Private Mac releases | `zeron-private-releases`, served only to the configured owner at `/fork-updates/*` |
| Secrets (local copy) | `~/.zeron-selfhost/secrets.json`. Never print, commit, or regenerate them. A new `VAULT_KEK` destroys every stored credential, and a new `AUTH_JWT_PRIVATE_KEY` signs everyone out. |

**Auth is our own, not WorkOS.** `AUTH_MODE=self` makes the edge its own
identity provider (`edge/src/self-auth/`):

- **Sign-in:** passkeys. The sign-in page is at `/user_management/authorize`, and the client id is `zeron-self`.
- **Accounts:** sign-up is closed. The first account uses `AUTH_SETUP_CODE`, which is refused once any user exists. Everyone after that needs an invite from `/admin/auth/*` with `ADMIN_TOKEN`.
- **Tokens:** our own ES256 JWTs. `/auth/exchange`, `/auth/refresh` and `/auth/orgs` keep their WorkOS-era wire shapes, so the Rust engine needs no changes.

Keep the WorkOS code paths working (upstream uses them), but don't send this
fork's traffic to WorkOS.

## Rules

- **Always pass `-c wrangler.clemann.jsonc` to wrangler** (in `edge/` or
  `edge/vault/`): deploy, secrets, r2, tail, everything. Without it, wrangler
  reads upstream's `wrangler.jsonc` and targets **upstream's** account
  (`b57dde68…`). Deploy the vault before the edge:
  ```sh
  cd edge/vault && npx wrangler deploy -c wrangler.clemann.jsonc
  cd edge && npx wrangler deploy -c wrangler.clemann.jsonc
  ```
- **Don't edit upstream's `edge/wrangler.jsonc` or `edge/vault/wrangler.jsonc`
  for our deployment.** Our settings live only in the `*.clemann.jsonc` files,
  so upstream merges stay conflict-free.
- **On every upstream merge, diff `edge/wrangler.jsonc` and
  `edge/vault/wrangler.jsonc`.** Mirror new Durable Objects, migrations,
  Workflows, bindings, crons and vars into the `*.clemann.jsonc` files by hand.
  Append new migration tags **after** ours (`self-auth-v1`); never reorder or
  rename existing tags. Leave out upstream's Stripe vars, staging env and
  zeron.sh routes. Then run `npm test` in `edge/` and redeploy.
- **Shared skills live in `.agents/skills/`.** Create and edit every repo
  skill there so all agents can discover it. `.claude/skills` is a tracked
  relative directory symlink to `../.agents/skills`; do not keep separate
  copies or add per-skill links. Git tracks the canonical skills and this
  symlink, while other local `.agents/` and `.claude/` state stays ignored.
  Preserve this layout and both skill exceptions if an upstream merge
  touches `.gitignore`.
- **Put extra git worktrees in `~/.zeron/worktrees/zeron/<name>`**, next to
  the ones Zeron creates for chats. Never put them under `target/` (`cargo
  clean` deletes it), `/tmp`, `/private/tmp`, `$TMPDIR` or an agent scratchpad
  (the folder disappears while git keeps the entry), or inside the checkout.
  Remove a worktree you created with `git worktree remove <path>` once its
  branch is merged and it has no uncommitted changes. Never use `--force`.
- **Don't push to `main` expecting CI to deploy.** `.github/workflows/deploy.yml`
  is upstream's and targets upstream's configs. It stays inert while the fork
  has no `CLOUDFLARE_API_TOKEN` secret. Don't add one.
- **The macOS app is the zgx interface (`apps/zgx`), built with
  `scripts/install-fork-macos.sh`.** zgx's release build (`--features beta`)
  ignores environment variables, so the script compiles our edge and sign-in
  client into it (`ZERON_FORK_EDGE_URL`, `ZERON_FORK_CLIENT_ID`, read by
  `apps/zgx/src/auth.rs`). The engine treats client id `zeron-self` as "the
  edge is the identity provider" and signs in at the edge
  (`crates/engine/src/lib.rs`), so headless engines need only
  `ZERON_EDGE_URL=https://zeron.clemann.app` and
  `ZERON_WORKOS_CLIENT_ID=zeron-self`. The script mirrors upstream's
  `scripts/package-zgx-macos.sh`, which can't be reused because it only
  accepts `x.y.z` / `x.y.z-beta.n` versions; our private releases are
  `x.y.z.n`.
- **On every upstream merge, also diff `scripts/package-zgx-macos.sh` and
  `apps/zgx/src/auth.rs`.** Carry bundle layout, plist and resource changes
  into `install-fork-macos.sh`, and keep the `fork_or` override on
  `PRODUCTION` if upstream reshapes that file.
- **Project icons on the Mac come from the engine** (`ReadProjectIcon`,
  `crates/engine/src/project_icon.rs`), the search the iPhone uses. The logic
  is in `apps/zgx/src/files/fork_artwork.rs`; upstream's `apps/zgx/src/files.rs`
  carries only `mod fork_artwork;` and one call at the top of `artwork()`.
  Keep both if an upstream merge touches that file.
- **The session card plugin's bridge** gives one plugin,
  `clemann-session-card` (`apps/zgx/plugins-fork/`), calls the plugin API
  lacks: `apps/zgx/src/plugins/fork_bridge.rs`, `apps/zgx/ui/screens/panel/fork_terminal.luau`
  and `crates/engine/src/rpc/fork_session_card.rs`. Upstream files carry only
  hooks: `mod fork_bridge;` and one `self.expose_fork(own)` line in
  `Bridge::expose` in `apps/zgx/src/plugins/mod.rs`, a `fork_terminal` branch in
  `apps/zgx/ui/screens/plugins/init.luau`, and in `crates/engine/src/rpc.rs`
  `mod fork_session_card;`, a `forwardable` check and a dispatch before the
  main `match`. Keep them on upstream merges.
- **The worktrees plugin** (`clemann-worktrees`) uses the same bridge (its ops
  in `fork_bridge.rs`). Its engine calls (`ForkListWorktrees`,
  `ForkRemoveWorktree`, `ForkPruneWorktrees`, `ForkDiskStatus`) are in
  `crates/engine/src/rpc/fork_worktrees.rs` and are routed through
  `fork_session_card.rs`, so `rpc.rs` adds only `mod fork_worktrees;`. Removal
  never passes `--force` and keeps any branch the default branch doesn't
  contain. Keep those rules if you change it: nothing may delete uncommitted
  work or unpushed commits, and automatic removal must also skip ignored
  files that exist only in that worktree and anything used in the last day.
- **Worktree builds share the main checkout's `target/`.**
  `scripts/fork-share-cargo-target.sh` writes
  `~/.zeron/worktrees/zeron/.cargo/config.toml`, which points root-workspace
  builds in every worktree there at `~/Code/_utils/zeron/target`. Builds take
  turns on its lock. Never run `cargo clean` in a worktree: it empties the
  shared folder. `apps/zgx/.cargo/config.toml` pins zgx to its own `target`
  (the two workspaces' C flags differ); keep its `[build]` lines on upstream
  merges. `install-fork-macos.sh` builds into the main checkout's two target
  folders from any worktree, one install at a time.
- **Files open in the panel update when they change on disk.** Keep these on
  upstream merges: `exceeds_watch_budget` in
  `crates/engine/src/workspace_files.rs` returns false on macOS and Windows
  (the 8,000-directory limit left large projects with a 120-second refresh);
  `apps/zgx/src/files/fork_outside.rs` watches open files outside the chat's
  folder, with a `mod` and an `install` line in `apps/zgx/src/files.rs` and a
  `Workspace.follow_outside(v)` line in `apps/zgx/ui/screens/files/init.luau`;
  and in `apps/zgx/ui/screens/files/workspace.luau`, `reread` compares
  `doc.hash` (per view), not the shared `w.meta` hash.
- **Desktop customisations are zgx plugins, not fork patches.** The GPUI app
  (`crates/ui`) is gone upstream. Don't re-fork the interface; build features
  as plugins (`apps/zgx/docs/plugins.md`). The pre-reset fork, with its
  project tabs, usage cards and other GPUI work, is tagged `fork-pre-zgx`.
- **Distributable Mac releases use `scripts/release-fork-macos.sh publish`.**
  This builds the app plus engine, signs and notarizes them, and publishes to
  the private bucket. `ZERON_FORK_BUILD` enables the authenticated private
  updater and a distinct build identity. See `docs/macos-private-updates.md`.
  Never publish fork artifacts into the public `RELEASES` binding.
- **iPhone fork builds use `scripts/ios/archive-fork.sh`.** It passes
  `apps/ios/Fork.clemann.xcconfig` (our Apple team, bundle IDs, edge and auth
  settings). See `docs/ios-testflight.md`. Normal iOS builds and Android
  still use upstream defaults; keep those defaults working.
- **Cloud sessions are off:** there's no `BOAT_API_KEY`, and Stripe billing
  isn't configured.

## Agent shell on this Mac

- `cargo`, `rustc` and `rustup` aren't on `PATH`. Start Rust commands with
  `export PATH="$HOME/.cargo/bin:$PATH"`.
- The Zeron app passes its own `ZERON_*` variables to agent shells. Put
  `unset -m 'ZERON_*';` before a test or build in the same call (it returns 1
  when nothing matches, so don't use `&&`). Otherwise `ZERON_RELEASES_URL`
  fails `desktop_checker_reports_a_newer_release_on_demand`. Keep them for
  commands that talk to the running app. Fork build scripts set their own
  `ZERON_FORK_*`.
- The shell is zsh, which rejects a command if an unquoted glob matches
  nothing. Quote globs: `--include='*.luau'`.
- Run anything longer than a few minutes in the background, with output to a
  log file. If your harness reports when it finishes, wait for that instead of
  sleeping or polling on the log.

## Testing the edge

`cd edge && npm run typecheck && npm test` (unit + workerd tiers).
`test/workerd/self-auth.workerd.test.ts` covers self-auth end to end with a
software passkey (`test/workerd/passkey-fake.ts`).

## Releasing changes to personal devices

Use [the release-fork skill](.agents/skills/release-fork/SKILL.md) when asked
to release, ship, publish an update, or update the installed apps after a
feature or merge. It covers private Mac updates, iPhone TestFlight, backend
deploys, validation, and version allocation. Read that file directly if the
agent's skill catalog does not list it; `.agents/skills/` is the tracked source.

Implementing a feature or merging code alone does not publish an app.
For a release request without a specified device, release the affected Mac
and iPhone clients; shared Rust/client changes can affect both. A backend-only
change needs a backend deploy, not new app builds. Report which app releases
were published and any remaining Apple processing. Do not replace or restart the
running home Mac app merely to publish an update for other devices.

For a changelog-first upstream review followed by a confirmed merge and
release, use
[upstream-changelog-and-pull](.agents/skills/upstream-changelog-and-pull/SKILL.md).
For directly authorized upstream syncs, use
[update-from-upstream](.agents/skills/update-from-upstream/SKILL.md), then
hand off to `release-fork` if shipping the merged changes was requested.
Pushing `main` alone does not publish either app.
