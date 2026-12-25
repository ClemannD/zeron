//! Fork: change events for a viewed file outside the chat's folder.
//!
//! `WatchWorkspaceFiles` covers only the folder, so each such file gets its
//! own FSEvents watch. Its changes go out as `files.events` frames under the
//! workspace's key, with the file's absolute path.

use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc, time::Duration};

use zgx_script::{ScriptHost, Value};

use super::{Files, operation_token, text};
use crate::{engine, plugins::file_events::FileEvents};

const DEBOUNCE: Duration = Duration::from_millis(100);

struct Follow {
    token: u64,
    users: u32,
    wake: zgx::task::LatestSender<()>,
}

#[derive(Default)]
struct Follows(RefCell<HashMap<(String, String), Follow>>);

impl Follows {
    /// Adds a user of the file. Returns a token when it's the first one.
    fn join(&self, id: (String, String), wake: zgx::task::LatestSender<()>) -> Option<u64> {
        let mut all = self.0.borrow_mut();
        if let Some(follow) = all.get_mut(&id) {
            follow.users += 1;
            return None;
        }
        let token = operation_token();
        all.insert(id, Follow { token, users: 1, wake });
        Some(token)
    }

    fn leave(&self, id: &(String, String)) {
        let mut all = self.0.borrow_mut();
        let Some(follow) = all.get_mut(id) else { return };
        follow.users -= 1;
        if follow.users == 0
            && let Some(follow) = all.remove(id)
        {
            follow.wake.send(());
        }
    }

    fn holds(&self, id: &(String, String), token: u64) -> bool {
        self.0.borrow().get(id).is_some_and(|follow| follow.token == token)
    }
}

pub(super) fn install(host: &ScriptHost, files: &Rc<Files>) {
    thread_local! {
        static FOLLOWS: Rc<Follows> = Rc::default();
    }
    let follows = FOLLOWS.with(Rc::clone);
    let (f, all) = (files.clone(), follows.clone());
    host.action("fork.follow_file", move |arg| {
        let id = id_of(&arg);
        let path = PathBuf::from(&id.1);
        if id.0.is_empty() || !path.is_absolute() {
            return;
        }
        let Some(events) = FileEvents::new() else { return };
        if let Some(token) = all.join(id.clone(), events.poke()) {
            engine::get().spawn(follow(f.clone(), all.clone(), id, token, path, events));
        }
    });
    host.action("fork.unfollow_file", move |arg| follows.leave(&id_of(&arg)));
}

fn id_of(arg: &Value) -> (String, String) {
    (text(arg.field("key")), text(arg.field("path")))
}

async fn follow(files: Rc<Files>, all: Rc<Follows>, id: (String, String), token: u64, path: PathBuf, mut events: FileEvents) {
    while all.holds(&id, token) {
        events.watch(vec![path.clone()], Vec::new());
        // The first pass reports a change too: the file may have changed
        // while its tab was hidden and nothing watched it.
        files.push_frame(&id.0, None, false, vec![modified(&id.1)]);
        if !events.changed().await {
            return;
        }
        zgx::timer::sleep(DEBOUNCE).await;
    }
}

fn modified(path: &str) -> Value {
    Value::record([("kind", Value::from("modified")), ("path", Value::from(path))])
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.unpark();
        }
    }

    #[test]
    fn a_write_on_disk_becomes_a_frame_until_the_viewer_leaves() {
        use std::{future::Future, task::{Context, Waker}, time::Instant};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plan.md");
        std::fs::write(&path, "first").unwrap();
        let (files, follows) = (Rc::new(Files::new()), Rc::<Follows>::default());
        let id = ("here:/proj".to_string(), path.to_str().unwrap().to_string());
        let events = FileEvents::new().unwrap();
        let token = follows.join(id.clone(), events.poke()).unwrap();
        let mut work = Box::pin(follow(files.clone(), follows.clone(), id.clone(), token, path.clone(), events));

        let waker = Waker::from(std::sync::Arc::new(Unpark(std::thread::current())));
        let mut until = |done: &dyn Fn() -> bool, limit: Duration| -> (bool, bool) {
            let end = Instant::now() + limit;
            loop {
                let ended = work.as_mut().poll(&mut Context::from_waker(&waker)).is_ready();
                if ended || done() || Instant::now() >= end {
                    return (done(), ended);
                }
                std::thread::park_timeout(Duration::from_millis(20));
            }
        };
        let frames = || files.frames.borrow().get(&id.0).map_or(0, |frames| frames.len());
        assert!(until(&|| frames() == 1, Duration::from_secs(5)).0, "opening reports once");
        // FSEvents can report the file's creation late.
        until(&|| false, Duration::from_millis(500));

        let before = frames();
        std::fs::write(&path, "second").unwrap();
        assert!(until(&|| frames() > before, Duration::from_secs(5)).0, "the write was never reported");

        follows.leave(&id);
        assert!(until(&|| false, Duration::from_secs(5)).1, "the watch outlived its viewer");
    }

    #[test]
    fn a_file_is_followed_until_its_last_viewer_leaves() {
        let follows = Follows::default();
        let id = ("here:/proj".to_string(), "/notes/a.md".to_string());
        let wake = || zgx::task::latest::<()>().0;
        let token = follows.join(id.clone(), wake()).expect("the first viewer starts the watch");
        assert!(follows.join(id.clone(), wake()).is_none());
        follows.leave(&id);
        assert!(follows.holds(&id, token));
        follows.leave(&id);
        assert!(!follows.holds(&id, token));
        follows.leave(&id);
        let again = follows.join(id.clone(), wake()).expect("a later viewer starts a new watch");
        assert_ne!(again, token);
        assert!(!follows.holds(&id, token));
    }
}
