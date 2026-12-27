//! Who is heard while a notification waits for its answer. Runs on a private bus, so it needs
//! `dbus-daemon` but no desktop.

use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

use futures_lite::StreamExt;
use zbus::{block_on, Connection, MessageStream};

use super::{NOTIFICATION_DEFAULT_BUS, NOTIFICATION_INTERFACE, NOTIFICATION_OBJECTPATH};
use crate::Notification;

const ID: u32 = 7;
const PATIENCE: Duration = Duration::from_secs(5);

/// The bus and the backend are chosen by environment variables: one backend at a time.
static ENVIRONMENT: Mutex<()> = Mutex::new(());

struct PrivateBus {
    daemon: Child,
    _environment: MutexGuard<'static, ()>,
}

impl PrivateBus {
    fn start() -> Self {
        let environment = ENVIRONMENT.lock().unwrap_or_else(|e| e.into_inner());
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon is needed for this test");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", address.trim());
        #[cfg(feature = "dbus")]
        std::env::remove_var(super::DBUS_SWITCH_VAR);
        PrivateBus {
            daemon,
            _environment: environment,
        }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// A program on the bus: the notification server, or any other.
struct Program(Connection);

impl Program {
    fn stranger() -> Self {
        Program(block_on(Connection::session()).unwrap())
    }

    fn server() -> Self {
        let program = Self::stranger();
        block_on(program.0.request_name(NOTIFICATION_DEFAULT_BUS)).unwrap();
        program
    }

    /// Runs `client` in a thread, answers its call to `Notify`, and returns its unique name.
    fn serve(&self, client: impl FnOnce() + Send + 'static) -> String {
        let mut calls = MessageStream::from(&self.0);
        thread::spawn(client);
        block_on(async {
            while let Some(Ok(call)) = calls.next().await {
                let header = call.header();
                if header.member().is_some_and(|member| member == "Notify") {
                    self.0.reply(&header, &ID).await.unwrap();
                    return header.sender().unwrap().to_string();
                }
            }
            panic!("no notification was shown");
        })
    }

    fn says_invoked(&self, to: Option<&str>, action: &str) {
        self.signal(to, "ActionInvoked", &(ID, action));
    }

    fn says_closed(&self, to: Option<&str>) {
        self.signal(to, "NotificationClosed", &(ID, 2u32));
    }

    fn signal<B: serde::Serialize + zbus::zvariant::DynamicType>(
        &self,
        to: Option<&str>,
        name: &str,
        body: &B,
    ) {
        block_on(self.0.emit_signal(
            to,
            NOTIFICATION_OBJECTPATH,
            NOTIFICATION_INTERFACE,
            name,
            body,
        ))
        .unwrap();
    }

    fn leaves(self) {
        // Given back first, for the next server: the bus may see the end of a connection late.
        block_on(self.0.release_name(NOTIFICATION_DEFAULT_BUS)).unwrap();
        block_on(self.0.close()).unwrap();
    }
}

/// Repeats `signal`, as nothing tells from outside when the client starts to listen.
fn repeat(times: u32, mut signal: impl FnMut()) {
    for _ in 0..times {
        signal();
        thread::sleep(Duration::from_millis(10));
    }
}

/// What the client hears when a stranger speaks first, to all or to `client` alone, and the server
/// after it.
fn heard_after_a_stranger(
    server: &Program,
    client: Option<&str>,
    answers: &mpsc::Receiver<String>,
) -> String {
    let stranger = Program::stranger();
    repeat(20, || {
        stranger.says_closed(client);
        stranger.says_invoked(client, "stranger");
    });
    heard_from_the_server(server, client, answers)
}

/// The first answer the client hears while the server repeats its own.
fn heard_from_the_server(
    server: &Program,
    client: Option<&str>,
    answers: &mpsc::Receiver<String>,
) -> String {
    let start = Instant::now();
    while start.elapsed() < PATIENCE {
        server.says_invoked(client, "server");
        if let Ok(answer) = answers.recv_timeout(Duration::from_millis(10)) {
            return answer;
        }
    }
    panic!("the server was not heard");
}

/// Shows a notification, then waits for its answer once told to `listen`.
fn show_and_wait(listen: mpsc::Receiver<()>, answer: mpsc::Sender<String>) {
    let handle = Notification::new()
        .action("server", "Server")
        .show()
        .unwrap();
    listen.recv().unwrap();
    handle.wait_for_action(|action| answer.send(action.to_owned()).unwrap());
}

fn only_the_server_that_shows_the_notification_is_heard(addressed: bool) {
    let server = Program::server();
    let (sender, answers) = mpsc::channel();
    let (listen, listens) = mpsc::channel();
    let client = server.serve(move || show_and_wait(listens, sender));
    listen.send(()).unwrap();
    let client = addressed.then_some(client.as_str());
    assert_eq!(heard_after_a_stranger(&server, client, &answers), "server");
    server.leaves();
}

fn handle_action_hears_only_the_server() {
    let server = Program::server();
    let (sender, answers) = mpsc::channel();
    thread::spawn(move || {
        super::handle_action(ID, |action| sender.send(format!("{action:?}")).unwrap())
    });
    assert_eq!(
        heard_after_a_stranger(&server, None, &answers),
        "Custom(\"server\")"
    );
    server.leaves();
}

fn the_wait_ends_when_the_server_leaves_the_bus(before_listening: bool) {
    let server = Program::server();
    let (sender, answers) = mpsc::channel();
    let (listen, listens) = mpsc::channel();
    server.serve(move || show_and_wait(listens, sender));
    let moment = Duration::from_millis(300);
    if before_listening {
        server.leaves();
        thread::sleep(moment);
        listen.send(()).unwrap();
    } else {
        listen.send(()).unwrap();
        thread::sleep(moment);
        server.leaves();
    }
    assert_eq!(
        answers.recv_timeout(PATIENCE),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

/// More signals than a queue holds arrive while the client starts to listen.
fn a_burst_does_not_silence_the_server() {
    let server = Program::server();
    let (sender, answers) = mpsc::channel();
    let (listen, listens) = mpsc::channel();
    let client = server.serve(move || show_and_wait(listens, sender));
    let burst = AtomicBool::new(true);
    thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                let stranger = Program::stranger();
                while burst.load(Ordering::Relaxed) {
                    stranger.signal(Some(&client), "NotificationClosed", &(ID + 1, 2u32));
                }
            });
        }
        thread::sleep(Duration::from_millis(50));
        listen.send(()).unwrap();
        thread::sleep(Duration::from_millis(500));
        burst.store(false, Ordering::Relaxed);
    });
    assert_eq!(
        heard_from_the_server(&server, Some(&client), &answers),
        "server"
    );
    server.leaves();
}

/// All on one bus: libdbus reads the address of the session bus once per process.
fn signals_come_from_the_server() {
    only_the_server_that_shows_the_notification_is_heard(false);
    only_the_server_that_shows_the_notification_is_heard(true);
    handle_action_hears_only_the_server();
    the_wait_ends_when_the_server_leaves_the_bus(true);
    the_wait_ends_when_the_server_leaves_the_bus(false);
    a_burst_does_not_silence_the_server();
}

#[test]
fn signals_come_from_the_server_with_zbus() {
    let _bus = PrivateBus::start();
    signals_come_from_the_server();
}

#[test]
#[cfg(feature = "dbus")]
fn signals_come_from_the_server_with_dbus_rs() {
    let _bus = PrivateBus::start();
    std::env::set_var(super::DBUS_SWITCH_VAR, "1");
    signals_come_from_the_server();
}
