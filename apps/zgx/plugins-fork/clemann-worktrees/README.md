# Worktrees

A Zeron plugin. `init.luau` is its code, `zeron-plugin.json` its manifest (permissions and settings) and `zeron.luau` Zeron's helpers.

It adds a Worktrees page to the sidebar, listing every linked worktree of the repositories this Mac's projects and chats use. Each row shows the worktree's size, branch, pull request and chats. A row also says whether removing its folder would lose anything: uncommitted or untracked changes, an operation in progress, a lock, or commits only a detached HEAD has. Ignored files that exist only there are listed too: git deletes those without asking. Build output, caches and files identical to the main checkout's don't count; app archives (`.xcarchive`) do.

- **Remove** asks once more, then removes the folder with `git worktree remove` (never `--force`). If chats still use the worktree, the button archives them first; it is hidden while a chat is running there. If the worktree has local-only files, the button says it deletes them. Zeron's own `zeron/…` branch is deleted only when the default branch has all its commits. Any other branch is kept.
- **Finished** worktrees have their work merged (by ancestry or a merged pull request), all their chats archived, nothing to lose, no local-only files, and no git activity for a day. Every 15 minutes the plugin removes them. With "Remove them automatically" switched off, it sends a notification about new ones instead.
- **Disk space**: a notification when free space on the disk holding worktrees or your home folder drops below the setting (50 GB by default).

The engine decides all of this and checks again before removing anything (`crates/engine/src/rpc/fork_worktrees.rs`). It needs a fork build with the bridge (`apps/zgx/src/plugins/fork_bridge.rs`). On an older build, the page says to update Zeron.
