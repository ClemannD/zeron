//! Fork: what our own plugins (apps/zgx/plugins-fork/) may ask of Zeron
//! beyond the plugin API, each plugin its own ops alone:
//!
//!   `plugin.<id>.fork_card { op = "info", session, device? }`
//!       the card's details from the session's own device (the engine's
//!       `ForkSessionCard`, crates/engine/src/rpc/fork_session_card.rs):
//!       `{ here, deviceName?, branch?, base?, additions?, deletions?,
//!       scripts, scriptsError? }` (`here`: on this device)
//!   `plugin.<id>.fork_card { op = "run", session, project, device?, script }`
//!       npm script `script` in a terminal tab of the session's panel, as a
//!       run action opens one (ui/screens/panel/fork_terminal.luau): the
//!       engine resolves the name again and runs it in the chat's checkout.
//!   `plugin.<id>.fork_card { op = "providers", device? }` (the usage cards)
//!       the agents switched on and installed on that device (this one
//!       without it), as Settings → Providers lists them: `{ id }` (the
//!       engine's `ListHarnesses`).
//!   `plugin.<id>.fork_card { op = "list" | "disk", device? }` (worktrees)
//!       the engine's `ForkListWorktrees` / `ForkDiskStatus` on that device.
//!   `plugin.<id>.fork_card { op = "remove", path, archive_chats?, discard_local?, device? }`
//!       `ForkRemoveWorktree`, which checks the worktree again before
//!       removing its folder.
//!   `plugin.<id>.fork_card { op = "prune", repo, device? }`
//!       `ForkPruneWorktrees` for that repository.
//!   (crates/engine/src/rpc/fork_worktrees.rs)
//!
//! Kept in its own file so plugins/mod.rs carries only the hooks.

use serde_json::json;
use zgx_script::Value;

use super::{Bridge, Own, json_value, value_json};

/// The plugins this bridge serves, by id, and the ops each may ask.
const ALLOWED: &[(&str, &[&str])] = &[
    ("clemann-session-card", &["info", "run"]),
    ("clemann-usage-cards", &["providers"]),
    ("clemann-worktrees", &["list", "disk", "remove", "prune"]),
];

/// The engine call behind each worktrees op, with its params.
fn worktree_call(op: &str, field: impl Fn(&str) -> Option<String>, archive: bool, discard: bool) -> Result<(&'static str, serde_json::Value), String> {
    Ok(match op {
        "list" => ("ForkListWorktrees", json!({})),
        "disk" => ("ForkDiskStatus", json!({})),
        "remove" => ("ForkRemoveWorktree", json!({ "path": field("path").ok_or("no path")?, "archiveChats": archive, "discardLocal": discard })),
        "prune" => ("ForkPruneWorktrees", json!({ "repoPath": field("repo").ok_or("no repo")? })),
        other => return Err(format!("unknown op {other}")),
    })
}

fn ops(id: &str) -> Option<&'static [&'static str]> {
    ALLOWED.iter().find(|(plugin, _)| *plugin == id).map(|(_, ops)| *ops)
}

fn allowed(id: &str) -> bool {
    ops(id).is_some()
}

impl Bridge {
    /// Serves `plugin.<id>.fork_card` (from `expose`), for an allowed plugin.
    pub(super) fn expose_fork(&self, own: Own) {
        if !allowed(own.id) {
            return;
        }
        let me = std::rc::Rc::downgrade(&self.me());
        let plugin = own.id.to_string();
        own.async_action("fork_card", move |asked: Value| {
            let (me, plugin) = (me.clone(), plugin.clone());
            async move {
                let asked = value_json(&asked);
                let field = |key: &str| asked[key].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
                let op = asked["op"].as_str().unwrap_or_default().to_owned();
                if !ops(&plugin).is_some_and(|ops| ops.contains(&op.as_str())) {
                    return Err(format!("unknown op {op}"));
                }
                if op == "providers" {
                    let mut params = json!({});
                    if let Some(device) = crate::files::route_to(field("device")).await {
                        params["targetDeviceId"] = json!(device);
                    }
                    let list = crate::engine::get().call("ListHarnesses", params).await?;
                    let on: Vec<_> = list
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|h| h["enabled"].as_bool().unwrap_or(true) && h["installed"].as_bool().unwrap_or(true))
                        .filter_map(|h| h["id"].as_str().map(|id| json!({ "id": id })))
                        .collect();
                    return Ok(json_value(&json!(on)));
                }
                if plugin == "clemann-worktrees" {
                    let archive = asked["archive_chats"].as_bool().unwrap_or(false);
                    let discard = asked["discard_local"].as_bool().unwrap_or(false);
                    let (method, mut params) = worktree_call(&op, field, archive, discard)?;
                    if let Some(device) = crate::files::route_to(field("device")).await {
                        params["targetDeviceId"] = json!(device);
                    }
                    let reply = crate::engine::get().call(method, params).await?;
                    return Ok(json_value(&reply));
                }
                let session = field("session").ok_or("no session")?;
                let device = crate::files::route_to(field("device")).await;
                match op.as_str() {
                    "info" => {
                        let mut params = json!({ "chatId": session });
                        let here = device.is_none();
                        if let Some(device) = device {
                            params["targetDeviceId"] = json!(device);
                        }
                        let mut card = crate::engine::get().call("ForkSessionCard", params).await?;
                        card["here"] = json!(here);
                        Ok(json_value(&card))
                    }
                    "run" => {
                        let project = field("project").ok_or("no project")?;
                        let script = field("script").ok_or("no script")?;
                        if script.chars().any(char::is_control) || script.len() > 200 {
                            return Err("not a script name".into());
                        }
                        let b = me.upgrade().ok_or("Zeron is closing")?;
                        let name = b.item(&plugin).map(|i| i.name().to_string()).unwrap_or_default();
                        b.request(
                            "fork_terminal",
                            &name,
                            json_value(&json!({
                                "session": session,
                                "project": project,
                                "device": field("device"),
                                "title": format!("npm run {script}"),
                                "action": format!("npm:{script}"),
                            })),
                        );
                        Ok(Value::from(true))
                    }
                    other => Err(format!("unknown op {other}")),
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_our_plugins_are_served_and_only_their_ops() {
        assert!(super::allowed("clemann-session-card"));
        assert!(super::allowed("clemann-usage-cards"));
        assert!(!super::allowed("github"));
        assert!(!super::allowed("clemann-session-card-x"));
        assert_eq!(super::ops("clemann-usage-cards"), Some(&["providers"][..]));
        assert!(!super::ops("clemann-usage-cards").unwrap().contains(&"run"));
        assert!(!super::ops("clemann-worktrees").unwrap().contains(&"run"));
    }

    type Asked = std::rc::Rc<std::cell::RefCell<Vec<serde_json::Value>>>;

    /// The worktrees plugin in a test shell, with a stand-in for the engine
    /// that lists one finished worktree and one with uncommitted changes.
    fn worktrees_app() -> (zgx_script::testing::TestApp, super::super::examples_tests::Heard, Asked) {
        worktrees_app_with(serde_json::json!([
            { "repoPath": "/code/app", "path": "/home/ada/.zeron/worktrees/app/quiet-cedar", "branch": "zeron/done",
              "managed": true, "missing": false, "changes": 0, "ahead": 0, "defaultRef": "origin/main",
              "sizeBytes": 7_000_000_000u64, "sizing": false, "chats": [{ "id": "c1", "archived": true, "busy": false }],
              "blockers": [], "finished": true, "removable": true },
            { "repoPath": "/code/app", "path": "/home/ada/.zeron/worktrees/app/calm-raven", "branch": "zeron/wip",
              "managed": true, "missing": false, "changes": 7, "sizing": true, "chats": [],
              "blockers": ["7 uncommitted changes."], "finished": true, "removable": false },
        ]))
    }

    fn worktrees_app_with(worktrees: serde_json::Value) -> (zgx_script::testing::TestApp, super::super::examples_tests::Heard, Asked) {
        use serde_json::json;
        use std::path::Path;

        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins-fork/clemann-worktrees");
        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("zeron-plugin.json")).unwrap()).unwrap();
        let item = super::super::Item {
            json: json!({
                "id": "clemann-worktrees", "name": manifest["name"], "status": "on", "entry": manifest["entry"],
                "snapshot": dir, "permissions": manifest["permissions"], "ui": {},
            }),
        };
        let world = super::super::examples_tests::world(json!({ "viewer": "ada" }));
        let (app, heard) = super::super::examples_tests::shell_with(vec![item], world);
        let asked = Asked::default();
        let listing = json!({
            "root": "/home/ada/.zeron/worktrees",
            "disks": [{ "path": "/home/ada", "availableBytes": 3_000_000_000u64, "totalBytes": 900_000_000_000u64 }],
            "worktrees": worktrees,
        });
        {
            let asked = asked.clone();
            app.host.async_action("plugin.clemann-worktrees.fork_card", move |v: zgx_script::Value| {
                let v: serde_json::Value = serde_json::from_str(&v.to_json()).unwrap();
                asked.borrow_mut().push(v.clone());
                let reply = match v["op"].as_str() {
                    Some("list") => listing.clone(),
                    Some("disk") => json!({ "disks": listing["disks"] }),
                    _ => json!({ "path": v["path"], "branchDeleted": true, "archived": [] }),
                };
                async move { Ok(super::super::json_value(&reply)) }
            });
        }
        (app, heard, asked)
    }

    fn removes(asked: &Asked) -> Vec<serde_json::Value> {
        asked.borrow().iter().filter(|v| v["op"] == "remove").cloned().collect()
    }

    fn notices(heard: &super::super::examples_tests::Heard) -> Vec<String> {
        heard.borrow().iter().filter(|(k, _)| k == "plugin.clemann-worktrees.notify").map(|(_, v)| v.clone()).collect()
    }

    #[test]
    fn the_worktrees_page_lists_worktrees_and_asks_before_removing() {
        let (mut app, heard, asked) = worktrees_app();
        assert_eq!(app.error(), None, "the plugin loads");
        let pages: Vec<String> = heard
            .borrow()
            .iter()
            .filter(|(k, _)| k == "plugin.clemann-worktrees.add_page")
            .map(|(_, v)| v.clone())
            .collect();
        assert!(pages.iter().any(|p| p.contains("Worktrees")), "{pages:?}");

        app.host.shared("plugins.pages", zgx_script::Value::Nil).set(super::super::json_value(&serde_json::json!([
            { "plugin": "clemann-worktrees", "plugin_name": "Worktrees", "id": "worktrees", "title": "Worktrees", "icon": "git-branch" }
        ])));
        app.frames(10);
        app.click(".plugin-page-row");
        assert!(app.wait_until(|app| app.tree().contains("quiet-cedar")), "{}", app.tree());
        let tree = app.tree();
        for want in ["calm-raven", "7 uncommitted changes.", "Finished", "Has work", "\"6.5 GB\"", "\"Measuring…\"", "2.8 GB free"] {
            assert!(tree.contains(want), "{want}: {tree}");
        }
        assert_eq!(tree.matches("button \"Remove\"").count(), 1, "only the clean worktree offers removal: {tree}");
        assert_eq!(app.error(), None);

        app.click("role:button \"Remove\"");
        app.frames(10);
        assert!(removes(&asked).is_empty(), "the first click only asks to confirm");
        app.click("role:button \"Remove folder\"");
        assert!(app.wait_until(|_| !removes(&asked).is_empty()));
        let sent = removes(&asked);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["path"], "/home/ada/.zeron/worktrees/app/quiet-cedar");
        assert_eq!(sent[0]["archive_chats"], false);
        assert_eq!(sent[0]["discard_local"], false);
        assert_eq!(app.error(), None);
    }

    #[test]
    fn finished_worktrees_are_announced_once_and_removed_only_when_switched_on() {
        let (mut app, heard, asked) = worktrees_app();
        let quarter_hour = 15 * 60 * 60;
        app.skip_frames(quarter_hour);
        assert!(app.wait_until(|_| notices(&heard).iter().any(|n| n.contains("1 finished worktree can be removed"))), "{:?}", notices(&heard));
        assert!(notices(&heard).iter().any(|n| n.contains("free on this Mac")), "below the 50 GB default: {:?}", notices(&heard));
        let told = notices(&heard).len();
        app.skip_frames(quarter_hour);
        app.frames(30);
        assert_eq!(notices(&heard).len(), told, "each is told once: {:?}", notices(&heard));
        assert!(removes(&asked).is_empty(), "nothing is removed unless switched on");

        app.host
            .shared("plugin.clemann-worktrees.settings", zgx_script::Value::Nil)
            .set(super::super::json_value(&serde_json::json!({ "auto_remove": true })));
        app.skip_frames(quarter_hour);
        assert!(app.wait_until(|_| !removes(&asked).is_empty()));
        let sent = removes(&asked);
        assert_eq!(sent.len(), 1, "only the finished one: {sent:?}");
        assert_eq!(sent[0]["path"], "/home/ada/.zeron/worktrees/app/quiet-cedar");
        assert_eq!(app.error(), None);
    }

    #[test]
    fn local_only_files_are_named_and_deleted_only_after_a_confirmed_click() {
        let kept = serde_json::json!([
            { "repoPath": "/code/app", "path": "/home/ada/.zeron/worktrees/app/warm-otter", "branch": "zeron/eval",
              "managed": true, "missing": false, "changes": 0, "ahead": 0, "defaultRef": "origin/main",
              "sizeBytes": 1_000_000_000u64, "sizing": false, "chats": [], "blockers": [],
              "localFiles": [".env", "eval/.data/"], "finished": true, "removable": false },
        ]);
        let (mut app, _heard, asked) = worktrees_app_with(kept);
        app.host
            .shared("plugin.clemann-worktrees.settings", zgx_script::Value::Nil)
            .set(super::super::json_value(&serde_json::json!({ "auto_remove": true })));
        app.skip_frames(15 * 60 * 60);
        app.frames(30);
        assert!(removes(&asked).is_empty(), "never removed automatically");

        app.host.shared("plugins.pages", zgx_script::Value::Nil).set(super::super::json_value(&serde_json::json!([
            { "plugin": "clemann-worktrees", "plugin_name": "Worktrees", "id": "worktrees", "title": "Worktrees", "icon": "git-branch" }
        ])));
        app.frames(10);
        app.click(".plugin-page-row");
        assert!(app.wait_until(|app| app.tree().contains("warm-otter")), "{}", app.tree());
        let tree = app.tree();
        for want in ["Local files", "ignored by git and only here: .env, eval/.data/"] {
            assert!(tree.contains(want), "{want}: {tree}");
        }
        app.click("role:button \"Remove\"");
        app.frames(10);
        assert!(removes(&asked).is_empty(), "the first click only asks to confirm");
        app.click("role:button \"Delete local files too\"");
        assert!(app.wait_until(|_| !removes(&asked).is_empty()));
        assert_eq!(removes(&asked)[0]["discard_local"], true);
        assert_eq!(app.error(), None);
    }

    #[test]
    fn worktree_ops_need_their_target() {
        let none = |_: &str| None;
        assert!(super::worktree_call("remove", none, false, false).is_err());
        assert!(super::worktree_call("prune", none, false, false).is_err());
        let path = |key: &str| (key == "path").then(|| "/wt".to_string());
        let (method, params) = super::worktree_call("remove", path, true, false).unwrap();
        assert_eq!(method, "ForkRemoveWorktree");
        assert_eq!(params["archiveChats"], true);
        assert_eq!(params["discardLocal"], false);
    }
}
