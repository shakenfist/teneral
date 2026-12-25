//! The daemon as an operator meets it: the real binary, a real socket
//! in a directory the test owns, and the real client.
//!
//! Every test that starts a daemon stops it, whatever the test's
//! outcome, and everything that waits does so with a bound. A daemon
//! left running after a failed assertion would hold its socket and its
//! store for the rest of the machine's uptime.
//!
//! Nothing here binds a listening socket of its own, and
//! [`stale_socket`] says why not: these tests are threads of one
//! process, and a descriptor one of them holds is a descriptor another
//! one's child can be holding a moment later.

use std::fs;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use teneral_api::client::Connection;
use teneral_api::proto::{self, request, response};

const BINARY: &str = env!("CARGO_BIN_EXE_teneral");

/// The longest any wait here lasts.
const BOUND: Duration = Duration::from_secs(20);

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A directory one test owns, removed when it ends.
struct Directory(PathBuf);

impl Directory {
    fn new(label: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "teneral-daemon-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("a temporary directory for a test");

        Self(path)
    }

    fn socket(&self) -> PathBuf {
        self.0.join("teneral.sock")
    }

    fn store(&self) -> PathBuf {
        self.0.join("store.sqlite")
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A daemon process, killed if the test did not stop it.
struct Daemon {
    child: Child,
    errors: PathBuf,
}

impl Daemon {
    /// Start one, without waiting for it to be ready.
    fn spawn(directory: &Directory, label: &str, store: &Path, socket: &Path) -> Self {
        Self::spawn_with(directory, label, store, socket, &[])
    }

    /// Start one with extra flags, without waiting for it to be ready.
    fn spawn_with(
        directory: &Directory,
        label: &str,
        store: &Path,
        socket: &Path,
        extra: &[&str],
    ) -> Self {
        let errors = directory.0.join(format!("{label}.stderr"));
        let child = Command::new(BINARY)
            .arg("serve")
            .arg("--store")
            .arg(store)
            .arg("--socket")
            .arg(socket)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&errors).expect("a file for the daemon's standard error"))
            .spawn()
            .expect("the daemon binary to start");

        Self { child, errors }
    }

    /// Start one and wait until it answers.
    fn start(directory: &Directory) -> Self {
        let daemon = Self::spawn(directory, "daemon", &directory.store(), &directory.socket());
        daemon.wait_until_serving();
        wait_until_answering(&directory.socket());

        daemon
    }

    /// Wait until it says it is serving, which is after it has bound
    /// the socket and opened the store. The socket accepting
    /// connections is earlier than that, so it is not the signal.
    ///
    /// It is not the signal for a front-end either. The daemon
    /// announces the control socket before it starts DHCPv4 or DNS,
    /// so this is the first of several startup lines and the rest are
    /// not written when it appears; a test that reads one of those
    /// waits for that line itself, with [`Daemon::wait_until_said`].
    fn wait_until_serving(&self) {
        self.wait_until_said("serving on");
    }

    /// Wait until `wanted` is somewhere in what it has said.
    fn wait_until_said(&self, wanted: &str) {
        let deadline = Instant::now() + BOUND;
        while !self.stderr().contains(wanted) {
            assert!(
                Instant::now() < deadline,
                "the daemon did not say {wanted:?} within {BOUND:?}; it said:\n{}",
                self.stderr()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.errors).unwrap_or_default()
    }

    /// Wait for it to exit, up to the bound.
    fn exit(&mut self) -> ExitStatus {
        let deadline = Instant::now() + BOUND;
        loop {
            if let Some(status) = self.child.try_wait().expect("the daemon to be waitable") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "the daemon did not exit within {BOUND:?}; it said:\n{}",
                self.stderr()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Kill it outright and reap it, which is how a daemon dies when
    /// it is given no chance to clean up after itself.
    fn kill(&mut self) {
        self.child.kill().expect("the daemon to be killable");
        self.child.wait().expect("the daemon to be reapable");
    }

    /// Ask it to stop the way systemd does, and wait for it.
    fn terminate(&mut self) -> ExitStatus {
        let status = Command::new("sh")
            .arg("-c")
            .arg(format!("kill -TERM {}", self.child.id()))
            .status()
            .expect("sh to run kill");
        assert!(status.success());

        self.exit()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Wait until something accepts a connection on `socket`.
fn wait_until_answering(socket: &Path) {
    let deadline = Instant::now() + BOUND;
    while UnixStream::connect(socket).is_err() {
        assert!(
            Instant::now() < deadline,
            "nothing answered on {} within {BOUND:?}",
            socket.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Leave behind what a killed daemon leaves: a socket file at
/// `directory`'s socket path with nothing listening on it.
///
/// Made by killing a daemon rather than by binding a `UnixListener`
/// here and dropping it, which is the shorter way and is a race. These
/// tests are threads of one process, and `Command::spawn` forks and
/// execs inside a single call while the other threads run on: between
/// that fork and that exec the child holds a copy of every descriptor
/// this process had open, so a listener bound and dropped in the
/// microseconds either side of somebody else's spawn is still
/// listening, in their child, until it execs. `SOCK_CLOEXEC` does not
/// help, because it closes the descriptor *at* the exec, which is the
/// end of the window rather than the start of it. Observed as this
/// test's own precondition failing about twice in forty runs, with
/// `/proc/net/unix` naming the holder as a child that had not yet
/// replaced its image.
///
/// A socket this process never held cannot be copied out of it, so the
/// file is left by a daemon that is sent SIGKILL once it is serving. It
/// is given a store of its own, so that what the next daemon opens is
/// the socket question and not a half-written database as well.
fn stale_socket(directory: &Directory) {
    let mut daemon = Daemon::spawn(
        directory,
        "killed",
        &directory.0.join("killed.sqlite"),
        &directory.socket(),
    );
    daemon.wait_until_serving();
    wait_until_answering(&directory.socket());
    daemon.kill();
}

/// Run the binary to completion with `arguments`, returning its exit
/// status and everything it printed.
fn run(arguments: &[&str]) -> (ExitStatus, String, String) {
    let mut child = Command::new(BINARY)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary to start");

    let mut stdout = child.stdout.take().expect("a piped stdout");
    let mut stderr = child.stderr.take().expect("a piped stderr");
    let out = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let err = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });

    let deadline = Instant::now() + BOUND;
    let status = loop {
        if let Some(status) = child.try_wait().expect("the binary to be waitable") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{arguments:?} did not finish within {BOUND:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    (
        status,
        out.join().expect("stdout reader"),
        err.join().expect("stderr reader"),
    )
}

fn mac(value: &str) -> proto::Selector {
    proto::Selector {
        kind: proto::SelectorKind::Mac as i32,
        value: value.to_owned(),
    }
}

#[test]
fn refuses_a_store_path_it_cannot_open() {
    let directory = Directory::new("badstore");
    let missing = directory.0.join("not-there");
    let store = missing.join("store.sqlite");
    let socket = directory.socket();

    let mut daemon = Daemon::spawn(&directory, "daemon", &store, &socket);
    let status = daemon.exit();

    assert!(!status.success(), "{}", daemon.stderr());
    assert!(
        daemon.stderr().contains("does not exist"),
        "{}",
        daemon.stderr()
    );
    // Refused rather than created somewhere unintended.
    assert!(!missing.exists());
    assert!(!socket.exists());

    // A path that is a directory, which SQLite would also refuse, is
    // named as what it is.
    let mut daemon = Daemon::spawn(&directory, "directory", &directory.0, &socket);
    assert!(!daemon.exit().success());
    assert!(
        daemon.stderr().contains("is a directory"),
        "{}",
        daemon.stderr()
    );
    assert!(!socket.exists());
}

#[test]
fn a_live_daemon_stops_a_second_starting_on_its_socket() {
    let directory = Directory::new("second");
    let first = Daemon::start(&directory);

    let other_store = directory.0.join("other.sqlite");
    let mut second = Daemon::spawn(&directory, "second", &other_store, &directory.socket());
    let status = second.exit();

    assert!(!status.success());
    assert!(
        second.stderr().contains("already answering"),
        "{}",
        second.stderr()
    );
    // It did not get as far as opening a store, and it did not take
    // the socket over: the first is still serving.
    assert!(!other_store.exists());
    wait_until_answering(&directory.socket());
    drop(first);
}

#[test]
fn a_stale_socket_file_does_not_stop_a_daemon_starting() {
    let directory = Directory::new("stale");

    stale_socket(&directory);
    assert!(directory.socket().exists());
    let probe = UnixStream::connect(directory.socket());
    assert!(
        probe.is_err(),
        "connected to a socket nobody listens on: {probe:?}"
    );

    let daemon = Daemon::start(&directory);
    assert!(
        daemon.stderr().contains("serving on"),
        "{}",
        daemon.stderr()
    );
}

#[test]
fn startup_says_which_store_it_is_and_shutdown_is_clean() {
    let directory = Directory::new("startup");
    let mut daemon = Daemon::start(&directory);

    let said = daemon.stderr();
    for wanted in ["epoch", "never minted", "schema version", "latest position"] {
        assert!(said.contains(wanted), "{wanted:?} missing from:\n{said}");
    }

    let status = daemon.terminate();
    assert!(status.success(), "{}", daemon.stderr());
    // The socket file is removed on the way out, so the next start has
    // nothing to probe.
    assert!(!directory.socket().exists());
    assert!(daemon.stderr().contains("stopping on SIGTERM"));
}

#[tokio::test]
async fn two_networks_holding_one_address_each_answer_for_themselves() {
    let directory = Directory::new("roundtrip");
    let daemon = Daemon::start(&directory);
    let socket = directory.socket();

    // The test runs as the daemon's own user, so it is the owning peer
    // and needs no token.
    let mut connection = Connection::connect(&socket, None)
        .await
        .expect("a connection as the owning peer");

    for (network, client) in [
        ("alpha", "00:11:22:33:44:55"),
        ("beta", "66:77:88:99:aa:bb"),
    ] {
        let created = connection
            .request(request::Kind::CreateNetwork(proto::CreateNetworkRequest {
                name: network.to_owned(),
            }))
            .await
            .expect("creating a network");
        assert!(
            !matches!(created.answer, Some(response::Answer::Refusal(_))),
            "{created:?}"
        );

        // The same address in both, for different clients.
        let bound = connection
            .request(request::Kind::CreateBinding(proto::CreateBindingRequest {
                network: network.to_owned(),
                selector: Some(mac(client)),
                address: proto::address("10.0.0.5".parse().expect("an address")),
                hostname: None,
                revoke_lease: None,
            }))
            .await
            .expect("creating a binding");
        assert!(
            !matches!(bound.answer, Some(response::Answer::Refusal(_))),
            "{bound:?}"
        );
    }

    for (network, client) in [
        ("alpha", "00:11:22:33:44:55"),
        ("beta", "66:77:88:99:aa:bb"),
    ] {
        let answer = connection
            .request(request::Kind::GetBinding(proto::GetBindingRequest {
                network: network.to_owned(),
                selector: Some(mac(client)),
            }))
            .await
            .expect("reading a binding");

        assert_eq!(answer.network.as_deref(), Some(network), "{answer:?}");
        match answer.answer {
            Some(response::Answer::Resource(proto::Resource {
                state: Some(proto::resource::State::Binding(binding)),
            })) => {
                assert_eq!(binding.network, network);
                assert_eq!(
                    binding.address,
                    proto::address("10.0.0.5".parse().expect("an address"))
                );
            }
            other => panic!("{network}: {other:?}"),
        }
    }

    // One network's client asked about in the other is not found, and
    // is refused without being answered from the wrong network.
    let crossed = connection
        .request(request::Kind::GetBinding(proto::GetBindingRequest {
            network: "beta".to_owned(),
            selector: Some(mac("00:11:22:33:44:55")),
        }))
        .await
        .expect("reading a binding");
    assert!(
        matches!(crossed.answer, Some(response::Answer::Refusal(_))),
        "{crossed:?}"
    );

    // And through the subcommand an operator would type.
    let socket_text = socket.to_str().expect("a utf-8 path");
    let (status, out, err) = run(&[
        "get",
        "--socket",
        socket_text,
        "binding",
        "alpha",
        "mac",
        "00:11:22:33:44:55",
    ]);
    assert!(status.success(), "{err}");
    assert!(
        out.contains("\"alpha\"") && !out.contains("\"beta\""),
        "{out}"
    );

    let (status, out, err) = run(&["diagnostics", "--socket", socket_text]);
    assert!(status.success(), "{err}");
    assert!(out.contains("schema_version"), "{out}");

    drop(connection);
    drop(daemon);
}

#[test]
fn help_names_every_flag_with_its_default() {
    let (status, help, _) = run(&["serve", "--help"]);
    assert!(status.success());

    // (flag, default), against the table the daemon is specified by.
    let flags = [
        ("--store", "/var/lib/teneral/store.sqlite"),
        ("--socket", "/run/teneral/teneral.sock"),
        ("--history-events", "50000"),
        ("--history-age", "21600"),
        ("--max-live-views", "64"),
        ("--max-connections", "256"),
        ("--heartbeat-seconds", "15"),
        ("--sweep-interval", "86400"),
        ("--dhcp-port", "67"),
        ("--dns-port", "53"),
    ];
    for (flag, default) in flags {
        assert!(help.contains(flag), "{flag} missing from:\n{help}");
        assert!(
            help.contains(&format!("[default: {default}]")),
            "{flag}'s default {default} missing from:\n{help}"
        );
    }

    // The two flags with no default, which are what make serving a
    // protocol something an operator asks for rather than something a
    // row in the store turns on.
    for flag in ["--dhcp-interface", "--dns-interface"] {
        assert!(help.contains(flag), "{flag} missing from:\n{help}");
    }

    // Every subcommand is named, and a client's help says where its
    // secret comes from.
    let (_, top, _) = run(&["--help"]);
    for command in [
        "serve",
        "get",
        "explain",
        "diagnostics",
        "mint-token",
        "mint-epoch",
        "watch",
    ] {
        assert!(top.contains(command), "{command} missing from:\n{top}");
    }
    let (_, client, _) = run(&["diagnostics", "--help"]);
    assert!(
        client.contains("--token-stdin") && client.contains("TENERAL_TOKEN"),
        "{client}"
    );
}

/// A daemon asked to serve DHCP on an interface no network has claimed
/// does not come up. The alternative is worse than not starting: it
/// would hold the protocol's port on that link and answer nothing,
/// while every client on it waited out its timeouts against a server
/// that was listening.
///
/// This is the one half of the DHCP wiring a test here can reach. The
/// refusal lands before any socket is opened, so it needs none of the
/// privilege the sockets do -- and the sockets themselves cannot be
/// opened by this suite at all, which is why the datapath is measured
/// in a lab with a real client instead.
#[test]
fn refuses_to_serve_dhcp_on_an_interface_no_network_has_claimed() {
    let directory = Directory::new("dhcpunclaimed");
    let mut daemon = Daemon::spawn_with(
        &directory,
        "daemon",
        &directory.store(),
        &directory.socket(),
        &["--dhcp-interface", "teneral0"],
    );

    let status = daemon.exit();

    assert!(!status.success(), "{}", daemon.stderr());
    let said = daemon.stderr();
    for wanted in ["teneral0", "no network has claimed", "root"] {
        assert!(said.contains(wanted), "{wanted:?} missing from:\n{said}");
    }
    // It refused rather than half-started: the control socket it had
    // already bound is gone again.
    assert!(!directory.socket().exists());
}

/// An interval the monotonic clock cannot name an instant that far
/// ahead of is refused by name, before the daemon creates anything.
///
/// Both flags that arm a timer are checked, because the failure they
/// share is not a refusal: arming one is `now` plus the interval, and
/// an instant the clock cannot name panics inside whichever task holds
/// the timer. That leaves the daemon running with its sweeper or a
/// consumer's stream dead and a backtrace where the flag's name should
/// have been.
#[test]
fn refuses_an_interval_further_ahead_than_the_clock_can_name() {
    for flag in ["--sweep-interval", "--heartbeat-seconds"] {
        let directory = Directory::new(&format!("interval{}", &flag[2..6]));
        let mut daemon = Daemon::spawn_with(
            &directory,
            "daemon",
            &directory.store(),
            &directory.socket(),
            &[flag, "18446744073709551615"],
        );

        let status = daemon.exit();

        assert!(!status.success(), "{}", daemon.stderr());
        let said = daemon.stderr();
        for wanted in [flag, "clock can name"] {
            assert!(said.contains(wanted), "{wanted:?} missing from:\n{said}");
        }
        // Refused before anything was created, so there is no socket
        // and no store left behind.
        assert!(!directory.socket().exists());
        assert!(!directory.store().exists());
    }
}

/// Two sockets on one port and one interface is a conflict the kernel
/// reports as a port already in use, naming neither the flag nor the
/// interface, so the flag is checked before a socket is opened.
#[test]
fn refuses_an_interface_named_twice_before_it_opens_anything() {
    let directory = Directory::new("dhcptwice");
    let mut daemon = Daemon::spawn_with(
        &directory,
        "daemon",
        &directory.store(),
        &directory.socket(),
        &[
            "--dhcp-interface",
            "teneral0",
            "--dhcp-interface",
            "teneral0",
        ],
    );

    let status = daemon.exit();

    assert!(!status.success(), "{}", daemon.stderr());
    let said = daemon.stderr();
    for wanted in ["--dhcp-interface teneral0", "more than once"] {
        assert!(said.contains(wanted), "{wanted:?} missing from:\n{said}");
    }
    assert!(!directory.socket().exists());
}

/// A namespace that does not exist is a refusal to start that names
/// it, as an interface no network has claimed is a refusal that names
/// that: a daemon which came up anyway would hold the protocol's port
/// while answering on a link it never reached.
///
/// Both flags, because each enters the namespace for itself, and a
/// refusal only one of them makes is a daemon serving half of what it
/// was asked for. What is proved here is the refusal and not the
/// entering: `setns` needs a privilege the build container does not
/// have, and the lab is where that half is measured.
#[test]
fn refuses_a_namespace_that_does_not_exist_naming_it() {
    for flag in ["--dhcp-interface", "--dns-interface"] {
        let directory = Directory::new(&format!("namespace{}", &flag[2..5]));
        let mut daemon = Daemon::spawn_with(
            &directory,
            "daemon",
            &directory.store(),
            &directory.socket(),
            &[flag, "ns-gw1/eth0"],
        );

        let status = daemon.exit();

        assert!(!status.success(), "{}", daemon.stderr());
        let said = daemon.stderr();
        for wanted in [
            "eth0",
            "ns-gw1",
            "/var/run/netns/ns-gw1",
            "could not be entered",
        ] {
            assert!(said.contains(wanted), "{wanted:?} missing from:\n{said}");
        }
        // It refused rather than half-started: the control socket it
        // had already bound is gone again.
        assert!(!directory.socket().exists());
    }
}

/// A daemon asked to serve DNS on an interface no network has claimed
/// does not come up, for the reason the DHCP half does not: it would
/// hold port 53 on that link and resolve nothing on it, while every
/// client on the link waited out its timeouts against a server that
/// was listening.
#[test]
fn refuses_to_serve_dns_on_an_interface_no_network_has_claimed() {
    let directory = Directory::new("dnsunclaimed");
    let mut daemon = Daemon::spawn_with(
        &directory,
        "daemon",
        &directory.store(),
        &directory.socket(),
        &["--dns-interface", "teneral0"],
    );

    let status = daemon.exit();

    assert!(!status.success(), "{}", daemon.stderr());
    let said = daemon.stderr();
    for wanted in ["teneral0", "no network has claimed", "root", "serve DNS"] {
        assert!(said.contains(wanted), "{wanted:?} missing from:\n{said}");
    }
    // It refused rather than half-started: the control socket it had
    // already bound is gone again.
    assert!(!directory.socket().exists());
}

/// The port this test's daemon serves DNS on.
///
/// Not 53, because a test must not take a well-known port -- which is
/// what `--dns-port` is for, rather than for a daemon that cannot bind
/// one. Named here so that the one test that binds it is the one place
/// to look if it is ever in use.
const DNS_PORT: u16 = 15353;

/// Two networks publishing the same suffix and holding the same name
/// at different addresses, with one interface served: the answer comes
/// from the network that claimed that interface and from no other.
///
/// This is the one half of the DNS wiring a test here can reach, and
/// it reaches more than the DHCP equivalent does: the sockets need no
/// privilege beyond the port, and loopback is an interface the build
/// container has. What it cannot do is serve *two* interfaces, there
/// being one, so the second network's zone is here as the answer that
/// must not come back.
///
/// Nothing in this process binds a listening socket: the daemon binds
/// the UDP socket and the TCP listener, and the query below is a
/// connection out. See [`stale_socket`] for why that distinction
/// matters in a suite that spawns children.
#[test]
fn serves_dns_for_the_network_that_claimed_the_interface() {
    let directory = Directory::new("dnsserve");
    let socket = directory.socket();
    let socket_text = socket.to_str().expect("a utf-8 path");

    // Configured through the client an operator would use, against a
    // daemon serving no DNS yet: the zones have to exist before the
    // catalog is built, which is what the restart below is for.
    let mut configuring = Daemon::start(&directory);
    for (network, address) in [("alpha", "10.0.0.11"), ("beta", "10.0.0.12")] {
        for arguments in [
            vec!["create-network", "--socket", socket_text, network],
            vec![
                "create-zone",
                "--socket",
                socket_text,
                network,
                "lan",
                "600",
            ],
            vec![
                "create-static-record",
                "--socket",
                socket_text,
                network,
                "printer.lan",
                "a",
                address,
            ],
        ] {
            let (status, _, err) = run(&arguments);
            assert!(status.success(), "{arguments:?}: {err}");
        }
    }
    // Loopback, which is the one interface the build container has,
    // claimed by alpha alone.
    let (status, _, err) = run(&[
        "attach-interface",
        "--socket",
        socket_text,
        "alpha",
        "root",
        "lo",
    ]);
    assert!(status.success(), "{err}");
    assert!(
        configuring.terminate().success(),
        "{}",
        configuring.stderr()
    );

    let port = DNS_PORT.to_string();
    let mut daemon = Daemon::spawn_with(
        &directory,
        "dns",
        &directory.store(),
        &socket,
        &["--dns-interface", "lo", "--dns-port", &port],
    );
    // Waited for by the DNS front-end's own line rather than by the
    // control plane's: the daemon announces the socket it serves on
    // before it starts a front-end, so "serving on" is no statement
    // about whether DNS has come up and the line read below has been
    // written.
    daemon.wait_until_said("serving DNS on lo");
    wait_until_answering(&socket);

    // The startup line, which is the whole of where an answer comes
    // from made visible.
    let said = daemon.stderr();
    for wanted in [
        "serving DNS on lo",
        "namespace root",
        "network alpha",
        "address 127.0.0.1/8",
        "zones [lan]",
        "0 upstream resolvers",
        // Empty, and said rather than left out: the names a network
        // sends out of its own zones are the whole of what leaves the
        // box, so "none" is the reading an operator needs and a line
        // that omitted the list where there was nothing in it would
        // leave them unable to tell that from an older daemon.
        "forwarded names []",
        "client names refused",
        "udp and tcp on port 15353",
    ] {
        assert!(said.contains(wanted), "{wanted:?} missing from:\n{said}");
    }

    // One query, over TCP, which is the transport this commit adds and
    // the first listening TCP socket in this tree.
    let reply = query_over_tcp(DNS_PORT, "printer.lan");

    // The `aa` bit, read out of the flags word rather than taken from
    // a library's rendering of it.
    assert_eq!(reply[2] & 0x04, 0x04, "the answer is authoritative");
    assert_eq!(u16::from_be_bytes([reply[6], reply[7]]), 1, "one answer");
    assert!(
        reply.ends_with(&[10, 0, 0, 11]),
        "alpha's address, not beta's: {reply:?}"
    );
    assert!(
        !reply.windows(4).any(|window| window == [10, 0, 0, 12]),
        "beta's address is nowhere in alpha's answer: {reply:?}"
    );

    // And the counters moved, read from the running daemon through the
    // same client. The wrong-network counter cannot move in a correct
    // system, which is what makes one non-zero reading unambiguous.
    let (status, out, err) = run(&["diagnostics", "--socket", socket_text]);
    assert!(status.success(), "{err}");
    assert!(
        out.contains("dns_queries_answered_authoritatively: 1"),
        "{out}"
    );
    assert!(out.contains("dns_queries_forwarded: 0"), "{out}");
    assert!(out.contains("dns_cross_network_answers: 0"), "{out}");

    assert!(daemon.terminate().success(), "{}", daemon.stderr());
}

/// Ask `port` for `name`'s address over TCP, and give back the reply
/// message without its length prefix.
///
/// Built by hand rather than with a resolver crate: the daemon's
/// dependencies are not this suite's to grow, and a query is a header,
/// a name and four octets.
fn query_over_tcp(port: u16, name: &str) -> Vec<u8> {
    use std::io::Write;

    let mut message = vec![
        // A fixed identifier, asserted on the way back.
        0x4e, 0x2a, // Recursion desired, which a client sets and this
        // daemon answers either way.
        0x01, 0x00, // One question, and nothing else.
        0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    for label in name.split('.') {
        message.push(u8::try_from(label.len()).expect("a label of fewer than 256 octets"));
        message.extend_from_slice(label.as_bytes());
    }
    // The root label, then A and IN.
    message.extend_from_slice(&[0, 0, 1, 0, 1]);

    let mut framed = u16::try_from(message.len())
        .expect("a query shorter than a TCP frame")
        .to_be_bytes()
        .to_vec();
    framed.extend_from_slice(&message);

    let mut stream = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .expect("the daemon's TCP listener");
    stream
        .set_read_timeout(Some(BOUND))
        .expect("a bound on the read");
    stream.write_all(&framed).expect("the query to be written");

    let mut length = [0_u8; 2];
    stream
        .read_exact(&mut length)
        .expect("the reply's length prefix");
    let mut reply = vec![0_u8; usize::from(u16::from_be_bytes(length))];
    stream.read_exact(&mut reply).expect("the reply itself");

    assert_eq!(
        &reply[..2],
        &[0x4e, 0x2a],
        "the reply carries the query's own identifier"
    );

    reply
}

/// The port the test below serves DNS on.
///
/// Not [`DNS_PORT`], because these tests are threads of one process
/// and two daemons serving at once must not want one port between
/// them.
const STOPPING_DNS_PORT: u16 = 15354;

/// A daemon serving a network, asked to stop, exits zero and says
/// nothing about having lost anything.
///
/// The exit status is what a service manager restarts on, and it has
/// two halves. A daemon that gave up on the last network it served
/// exits non-zero, so that `Restart=on-failure` restarts it; a daemon
/// asked to stop exits zero, however many networks it was serving at
/// the time. This is the half a test here can reach: the other needs
/// a served socket destroyed under the process, which needs a
/// privilege this suite does not have, and the lab is where it is
/// measured.
#[test]
fn a_daemon_serving_a_network_stops_on_a_signal_without_blaming_its_sockets() {
    let directory = Directory::new("dnsstop");
    let socket = directory.socket();
    let socket_text = socket.to_str().expect("a utf-8 path");

    // Configured against a daemon serving no DNS yet, for the reason
    // the test above configures one: the catalog is built when the
    // front-end starts.
    let mut configuring = Daemon::start(&directory);
    for arguments in [
        vec!["create-network", "--socket", socket_text, "alpha"],
        vec![
            "create-zone",
            "--socket",
            socket_text,
            "alpha",
            "lan",
            "600",
        ],
        vec![
            "attach-interface",
            "--socket",
            socket_text,
            "alpha",
            "root",
            "lo",
        ],
    ] {
        let (status, _, err) = run(&arguments);
        assert!(status.success(), "{arguments:?}: {err}");
    }
    assert!(
        configuring.terminate().success(),
        "{}",
        configuring.stderr()
    );

    let port = STOPPING_DNS_PORT.to_string();
    let mut daemon = Daemon::spawn_with(
        &directory,
        "dnsstop",
        &directory.store(),
        &socket,
        &["--dns-interface", "lo", "--dns-port", &port],
    );
    daemon.wait_until_said("serving DNS on lo");
    wait_until_answering(&socket);

    let status = daemon.terminate();
    let said = daemon.stderr();

    assert!(status.success(), "{said}");
    assert!(said.contains("stopping on SIGTERM"), "{said}");
    assert!(said.contains("stopped"), "{said}");
    // The per-network machinery is silent on an ordinary stop: a
    // network nobody lost is not a network to log about, and a line
    // here would have an operator looking for a failure there was not.
    for unwanted in ["no network is served any longer", "can no longer be served"] {
        assert!(!said.contains(unwanted), "{unwanted:?} in:\n{said}");
    }
}
