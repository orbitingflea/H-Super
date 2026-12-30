use super::{read_mic_scene, set_mic_scene, MicScene};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

type Completion = Box<dyn FnOnce(Result<(), String>) + Send>;

enum Request {
    Refresh,
    Select(MicScene, Completion),
}

#[derive(Default)]
struct View {
    scene: Option<MicScene>,
    sampled: Option<Instant>,
}

static VIEW: Mutex<View> = Mutex::new(View {
    scene: None,
    sampled: None,
});
static REQUESTS: OnceLock<Sender<Request>> = OnceLock::new();

fn requests() -> &'static Sender<Request> {
    REQUESTS.get_or_init(|| {
        let (tx, rx) = channel();
        std::thread::spawn(move || run(rx, read_mic_scene, set_mic_scene, publish));
        tx
    })
}

fn publish(scene: Option<MicScene>) {
    let changed = {
        let mut view = VIEW.lock().unwrap();
        let changed = view.scene != scene;
        view.scene = scene;
        view.sampled = Some(Instant::now());
        changed
    };
    if changed {
        crate::reactor::notify_refresh();
    }
}

fn run(
    rx: Receiver<Request>,
    read: impl Fn() -> Option<MicScene>,
    write: impl Fn(MicScene) -> Result<(), String>,
    update: impl Fn(Option<MicScene>),
) {
    update(read());
    for request in rx {
        match request {
            Request::Refresh => update(read()),
            Request::Select(scene, done) => {
                let result = write(scene);
                update(if result.is_ok() { Some(scene) } else { read() });
                done(result);
            }
        }
    }
}

pub fn current() -> Option<MicScene> {
    let tx = requests();
    let mut view = VIEW.lock().unwrap();
    if view
        .sampled
        .is_some_and(|at| at.elapsed() >= Duration::from_secs(5))
    {
        view.sampled = None;
        let _ = tx.send(Request::Refresh);
    }
    view.scene
}

pub fn select(scene: MicScene, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    if let Err(err) = requests().send(Request::Select(scene, Box::new(done))) {
        if let Request::Select(_, done) = err.0 {
            done(Err("Realtek audio service unavailable".into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_probe_does_not_block_requests_and_results_follow_command_order() {
        let (tx, rx) = channel();
        let (resume, wait) = channel();
        let (publish, updates) = channel();
        let worker = std::thread::spawn(move || {
            run(
                rx,
                || wait.recv().unwrap(),
                |scene| {
                    if scene == MicScene::Ambient {
                        Err("unavailable".into())
                    } else {
                        Ok(())
                    }
                },
                |scene| publish.send(scene).unwrap(),
            )
        });
        tx.send(Request::Select(MicScene::Group, Box::new(|r| r.unwrap())))
            .unwrap();
        tx.send(Request::Select(
            MicScene::Ambient,
            Box::new(|r| assert!(r.is_err())),
        ))
        .unwrap();
        assert!(updates.try_recv().is_err());
        resume.send(Some(MicScene::Single)).unwrap();
        resume.send(Some(MicScene::Group)).unwrap();
        drop(tx);
        worker.join().unwrap();
        assert_eq!(
            updates.into_iter().collect::<Vec<_>>(),
            [
                Some(MicScene::Single),
                Some(MicScene::Group),
                Some(MicScene::Group)
            ]
        );
    }
}
