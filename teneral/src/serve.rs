//! The daemon.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use teneral_api::{DnsCounters, Listener, ServerConfig};
use teneral_dhcp::datapath::Namespaces;
use teneral_store::{BindingStore, Retention, SqliteStore, SystemClock, TokenStore};
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

use crate::cli::{ServeArgs, ServedInterface};
use crate::dhcp;
use crate::dns;
use crate::events;
use crate::networks::Networks;
use crate::sweep;

type Failure = Box<dyn std::error::Error>;

/// How long a stopping daemon waits for open connections to finish
/// what they are sending before it gives up on them. Long enough for a
/// final event to cross a local socket, short enough that a peer that
/// never reads cannot hold a restart hostage.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Standard error, one line a message. See `main` for why there is no
/// logging framework behind it, and [`crate::events`] for how a
/// library's own events reach the same place.
pub(crate) fn log(message: &str) {
    eprintln!("teneral: {message}");
}

/// Wait for this daemon to have no network left to serve, or forever
/// where it serves none to begin with.
///
/// `None` is the daemon asked for neither front-end, and it waits
/// forever so that the select below can hold the arm without knowing
/// which daemon it is.
///
/// Here rather than in either front-end, for the reason [`named_once`]
/// is: what each of them loses is a network, the count of what is left
/// is one count across both, and a copy of this in each would be two
/// waits that could each stop a daemon the other was still serving on.
/// What has ended differs between them -- a DHCPv4 socket being a
/// socket and a DNS server owning one -- and this only waits.
pub(crate) async fn wait_for_failure(watcher: Option<watch::Receiver<bool>>) {
    let Some(mut watcher) = watcher else {
        std::future::pending::<()>().await;

        return;
    };

    loop {
        if *watcher.borrow_and_update() {
            return;
        }

        // Every sender gone means the registry was dropped, which
        // happens when the daemon is already stopping. That is not a
        // failure to report, so this waits out whatever else is
        // stopping the daemon rather than claiming one.
        if watcher.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Refuse a list that names one namespace's interface twice.
///
/// Two sockets on one port and one interface is a conflict the kernel
/// reports as a port already in use, which names neither the flag nor
/// the interface that caused it. Checked over the whole list before
/// anything is opened, so that the refusal comes before a socket does.
///
/// The pair and not the bare name, because an interface is one only
/// within its namespace: two namespaces each holding an `eth0` are two
/// interfaces and the ordinary case here, and each socket names its
/// own, so the kernel has nothing to object to. A repeat of the same
/// pair is the conflict this exists for, and is still refused.
///
/// Here rather than in either front-end because both have the list and
/// both have the conflict, and the flag it names is a parameter: two
/// copies of this would be two chances for one of them to stop
/// checking.
pub(crate) fn named_once(flag: &str, interfaces: &[ServedInterface]) -> Result<(), Failure> {
    let mut seen: Vec<(&str, &str)> = Vec::with_capacity(interfaces.len());

    for served in interfaces {
        let pair = (served.namespace.as_str(), served.ifname.as_str());

        if seen.contains(&pair) {
            return Err(format!("{flag} {served} was given more than once").into());
        }
        seen.push(pair);
    }

    Ok(())
}

pub fn run(runtime: Runtime, args: &ServeArgs) -> Result<(), Failure> {
    // Everything that can be refused is refused before anything is
    // created, so that a refusal leaves nothing behind.
    let retention = Retention::new(args.history_events, args.history_age)?;
    check_store_path(&args.store)?;

    // Before anything that could report one, so that a library's own
    // account of a failure is not the one diagnostic this daemon
    // discards.
    events::install()?;

    let mut config = ServerConfig::new(&args.socket);
    config.max_live_views = to_usize("--max-live-views", args.max_live_views)?;
    config.max_connections = to_usize("--max-connections", args.max_connections)?;
    config.heartbeat = to_interval("--heartbeat-seconds", args.heartbeat_seconds)?;
    let sweep_every = to_interval("--sweep-interval", args.sweep_interval)?;

    let (store, stopped) = runtime.block_on(serve(config, args, retention, sweep_every))?;

    // The order is the point, and it is why this is not left to the
    // end of scope. The listener has stopped accepting and every open
    // stream has been told this daemon is stopping, and `serve` has
    // waited for the connections to finish with the store. Only now is
    // the runtime dropped, which cancels whatever did not finish in
    // time and so releases the views those connections held. The store
    // goes last, because dropping it stops its writer thread and joins
    // it: a store dropped while a connection still held a view would
    // be a daemon blocked on a thread that something was still using.
    runtime.shutdown_timeout(STOP_GRACE);
    drop(store);

    log("stopped");
    outcome(stopped)
}

/// Why the daemon stopped.
enum Stopped {
    /// Because it was asked to, by SIGINT or SIGTERM.
    Asked,
    /// Because it had no network left to serve.
    WithNothingLeft,
}

/// The status a stop deserves.
///
/// A daemon that gave up on the last network it served did not finish
/// its work: `Restart=on-failure` restarts on the status and never on
/// the log line, so success here is a process that stays down with
/// nothing watching it. Being asked to stop is not a failure, however
/// many networks were being served at the time.
fn outcome(stopped: Stopped) -> Result<(), Failure> {
    match stopped {
        Stopped::Asked => Ok(()),
        Stopped::WithNothingLeft => {
            Err("no network could be served any longer; each loss is logged above".into())
        }
    }
}

/// Bind, open, announce and serve until asked to stop. Hands the store
/// back rather than dropping it, so that the caller decides when its
/// writer thread is joined.
async fn serve(
    mut config: ServerConfig,
    args: &ServeArgs,
    retention: Retention,
    sweep_every: Duration,
) -> Result<(Arc<SqliteStore>, Stopped), Failure> {
    let store_path = args.store.as_path();

    // One set of DNS counters, held by the front-end that moves them
    // and by the listener that reports them. The front-end is in a
    // crate that does not depend on the control plane, so this is the
    // one place the two meet.
    let dns_counters = Arc::new(DnsCounters::new());
    config.dns_counters = Arc::clone(&dns_counters);

    // The socket before the store. Binding is what finds out that a
    // live daemon already answers on this path, and that has to come
    // first: opening the same database file under a running daemon
    // would be a second writer on it before anything had refused.
    // A failure after this drops the listener, which removes the
    // socket file again.
    let listener = Listener::bind(config).await?;

    let store = Arc::new(
        SqliteStore::with_clock_and_retention(store_path, Arc::new(SystemClock), retention)
            .await
            .map_err(|error| format!("opening the store at {}: {error}", store_path.display()))?,
    );

    announce(&store, store_path, listener.path()).await?;

    // One handle per namespace an interface is served in, held for as
    // long as this daemon serves anything: the thread inside a
    // namespace creates that namespace's sockets and is also where an
    // address in it is read, so it outlives the binding rather than
    // ending with it. Both front-ends are given the same registry,
    // because a namespace serving DHCPv4 and DNS is one namespace.
    let mut namespaces = Namespaces::new();

    // One registry of served networks for both front-ends, because a
    // network served DHCPv4 and DNS is one network: it is what decides
    // which sockets a failure closes and when nothing is left to
    // serve.
    let networks = Networks::new();

    // After the store, because what may be served is what the store
    // says, and before anything is answered, because an interface that
    // cannot be served is a refusal to start rather than a daemon that
    // listens on a privileged port and answers nothing.
    let dhcp = dhcp::start(&store, args, &mut namespaces, &networks).await?;

    // And DNS, after the same refusals and for the same reason: an
    // interface that cannot be served is a refusal to start rather
    // than a daemon holding port 53 and resolving nothing on it.
    let dns = dns::start(&store, args, &dns_counters, &mut namespaces, &networks).await?;

    // After every refusal above, so that a daemon which is not going
    // to come up has not started a timer holding a handle on the
    // store. Nothing is swept until one interval has passed, and the
    // store's answers do not wait for a sweep in any case.
    let sweeper = sweep::start(Arc::clone(&store) as Arc<dyn BindingStore>, sweep_every);

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    // Pends forever when no network is served, so that the daemon
    // asked for neither front-end waits on exactly what it waited on
    // before. One arm for both of them: each front-end's failures are
    // losses of networks, and a network is gone when every socket
    // serving it is.
    let nothing_left = networks.exhausted();
    let stop = async move {
        tokio::select! {
            _ = interrupt.recv() => log("stopping on SIGINT"),
            _ = terminate.recv() => log("stopping on SIGTERM"),
            _ = wait_for_failure(nothing_left) => log(
                "stopping: no network is served any longer, and a daemon that holds the \
                 protocol's port while answering nothing on it is worse than one that stopped",
            ),
        }
    };

    let bindings: Arc<dyn BindingStore> = Arc::clone(&store) as Arc<dyn BindingStore>;
    let tokens: Arc<dyn TokenStore> = Arc::clone(&store) as Arc<dyn TokenStore>;
    listener.serve(bindings, tokens, stop).await?;

    // Read here rather than in the arm above, because what the exit
    // status answers is whether anything was still being served when
    // this daemon stopped, and the stops below are not losses.
    let stopped = if networks.is_exhausted() {
        Stopped::WithNothingLeft
    } else {
        Stopped::Asked
    };

    // The sweeper and the sockets before the store, and before the
    // wait below. Each of those tasks holds a handle on the store, so
    // leaving them running would make that wait time out rather than
    // find the store unused -- and a store dropped under a task still
    // writing a sweep or reading a socket would be a daemon blocked
    // on a thread something was still using. The sweeper first,
    // because it is the one that writes.
    sweeper.stop().await;
    if let Some(dhcp) = dhcp {
        dhcp.stop().await;
    }
    if let Some(dns) = dns {
        dns.stop().await;
    }

    // `serve` has stopped accepting and told every stream, but the
    // connection tasks send their final event on their own time, and
    // each holds the store until it has. Wait for them rather than
    // racing them, with a bound for the peer that never reads.
    let deadline = tokio::time::Instant::now() + STOP_GRACE;
    while Arc::strong_count(&store) > 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    Ok((store, stopped))
}

/// Say what this daemon is serving.
///
/// The epoch, who minted it and when, the schema version and the
/// latest position are how an operator tells a store that has been
/// minted since a restore from one that has not. The daemon does not
/// try to detect a restored file itself, because any detector needs
/// state outside the database and a restore rewinds that too; this
/// line is the cheap thing that does survive, as long as somebody
/// reads it.
async fn announce(store: &SqliteStore, store_path: &Path, socket: &Path) -> Result<(), Failure> {
    let identity = store
        .identity()
        .await
        .map_err(|error| format!("reading the store's identity: {error}"))?;
    let latest = store.subscribe().borrow().clone();

    let minted = match identity.minted_at {
        Some(at) => format!(
            "minted by {} at {at} (seconds since the Unix epoch)",
            identity.minted_by
        ),
        None => format!(
            "never minted, as created with the database ({})",
            identity.minted_by
        ),
    };

    log(&format!(
        "store {}: epoch {}, {minted}, schema version {}, latest position {latest}",
        store_path.display(),
        identity.epoch.as_str(),
        store.schema_version(),
    ));
    log(&format!("serving on {}", socket.display()));

    Ok(())
}

/// Refuse a store path that cannot be what the operator meant.
///
/// SQLite creates a database file that is not there, which is right
/// for a first start and wrong for a typo: the daemon would come up
/// serving an empty database at the mistaken path, with a fresh epoch
/// that every consumer would then be told to resync to. It does not
/// create directories, so insisting that the parent exists is what
/// turns a wrong path into a refusal. Anything else that stops the
/// file being opened is reported by the open itself.
fn check_store_path(path: &Path) -> Result<(), Failure> {
    if path.is_dir() {
        return Err(format!("the store path {} is a directory", path.display()).into());
    }

    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };

    if !parent.is_dir() {
        return Err(format!(
            "the store path {} is in a directory that does not exist; create it rather than \
             having the daemon guess",
            path.display()
        )
        .into());
    }

    Ok(())
}

fn to_usize(flag: &str, value: u64) -> Result<usize, Failure> {
    usize::try_from(value)
        .map_err(|_| format!("{flag} {value} does not fit in this platform's usize").into())
}

/// A flag's seconds as an interval a timer can be armed with.
///
/// Refused here rather than where the timer is armed, because arming
/// one is `now` plus this and an instant the monotonic clock cannot
/// name is a panic -- inside whichever task holds that timer, a
/// stream's or the sweeper's, which leaves the daemon running with
/// that part of it dead and a backtrace where the name of the flag
/// should have been. This is the only check: an interval the clock can
/// name is one the timer can use, and no ceiling is invented for it.
fn to_interval(flag: &str, seconds: u64) -> Result<Duration, Failure> {
    let interval = Duration::from_secs(seconds);

    if tokio::time::Instant::now().checked_add(interval).is_none() {
        return Err(format!(
            "{flag} {seconds} is further ahead than this machine's clock can name"
        )
        .into());
    }

    Ok(interval)
}

#[cfg(test)]
mod tests {
    use super::{Stopped, named_once, outcome};
    use crate::cli::ServedInterface;

    /// The flag these are all about, named as an operator wrote it.
    const FLAG: &str = "--dhcp-interface";

    fn served(pairs: &[(&str, &str)]) -> Vec<ServedInterface> {
        pairs
            .iter()
            .map(|(namespace, ifname)| ServedInterface {
                namespace: (*namespace).to_owned(),
                ifname: (*ifname).to_owned(),
            })
            .collect()
    }

    /// Two networks, each with an interface called `eth0` in a
    /// namespace of its own: two interfaces, two sockets, and each
    /// socket names its own, so there is no conflict for the kernel to
    /// report. Refusing this would make the configuration this phase
    /// exists for unserveable.
    #[test]
    fn two_namespaces_may_each_hold_one_interface_name() {
        assert!(named_once(FLAG, &served(&[("ns-gw1", "eth0"), ("ns-gw2", "eth0")])).is_ok());
    }

    /// The conflict this check exists for, which the kernel reports as
    /// a port already in use and names neither the flag nor the
    /// interface for.
    #[test]
    fn one_pair_twice_is_refused_naming_the_flag() {
        let refused = named_once(FLAG, &served(&[("ns-gw1", "eth0"), ("ns-gw1", "eth0")]))
            .expect_err("a repeated pair");

        assert_eq!(
            refused.to_string(),
            "--dhcp-interface ns-gw1/eth0 was given more than once"
        );
    }

    /// `eth0` and `root/eth0` are two spellings of one attachment, so
    /// the pair they parse to is what the check compares and the
    /// refusal reads as the operator wrote it.
    #[test]
    fn the_two_spellings_of_an_unnamespaced_interface_are_one_pair() {
        let refused = named_once(FLAG, &served(&[("root", "eth0"), ("root", "eth0")]))
            .expect_err("a repeated pair");

        assert_eq!(
            refused.to_string(),
            "--dhcp-interface eth0 was given more than once"
        );
    }

    /// A daemon asked to stop and stopping is not a failure, which is
    /// the half of the exit status a service manager reads on every
    /// ordinary restart.
    #[test]
    fn a_daemon_asked_to_stop_succeeded() {
        assert!(outcome(Stopped::Asked).is_ok());
    }

    /// And the half that was wrong: a daemon which gave up on every
    /// network it served reported success, so `Restart=on-failure`
    /// left it down.
    #[test]
    fn a_daemon_that_lost_every_network_failed() {
        let failure = outcome(Stopped::WithNothingLeft).expect_err("a daemon that gave up");

        assert_eq!(
            failure.to_string(),
            "no network could be served any longer; each loss is logged above"
        );
    }
}
