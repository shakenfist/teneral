//! Which networks this daemon is still serving.
//!
//! One socket that can no longer be read is a question about scope.
//! The port it holds is held on one interface, and the clients it can
//! no longer answer are one network's -- so what stops is that
//! network: its sockets are closed, because a daemon that holds the
//! protocol's port while answering nothing on it is worse than one
//! that stopped, and the daemon goes on serving the rest. When the
//! last served network has gone the daemon stops, and stops with a
//! failing status, because that is the point at which the same
//! sentence is true of the whole process.
//!
//! Both front-ends register here. A network served DHCPv4 and DNS is
//! one network, either front-end losing it is the same loss, and
//! counting what is left per front-end would stop a daemon still
//! answering on every network the other one serves.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;

/// The networks being served, and what says one of them is not.
pub(crate) struct Networks {
    live: Mutex<Live>,
    /// True while a daemon that was serving networks is serving none.
    ///
    /// Held rather than counted down, so that a wait which arrives
    /// after the last network has gone reads it rather than waiting
    /// for a loss that has already happened. Registering a network
    /// clears it.
    exhausted: watch::Sender<bool>,
}

/// What is served, and whether anything ever was.
struct Live {
    /// One entry per network still served, holding what tells the
    /// tasks serving it to stop.
    networks: HashMap<String, watch::Sender<bool>>,
    /// Whether a network was ever served. A daemon asked for neither
    /// front-end serves none from the start, and is not a daemon that
    /// has lost the ones it had.
    any: bool,
}

/// One network's place in the registry, held by each task serving it.
#[derive(Clone)]
pub(crate) struct Serving {
    networks: Arc<Networks>,
    network: String,
    stopping: watch::Receiver<bool>,
}

impl Networks {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            live: Mutex::new(Live {
                networks: HashMap::new(),
                any: false,
            }),
            exhausted: watch::channel(false).0,
        })
    }

    /// Register `network` as served, and hand back the place a task
    /// serving it reports to.
    ///
    /// Called while the daemon is starting and idempotent: a network
    /// served on two interfaces, or by both front-ends, is one network
    /// with one signal, and each caller is given a view of that one.
    pub(crate) fn serving(self: &Arc<Self>, network: &str) -> Serving {
        let mut live = self.live();

        live.any = true;
        // A network registered after the last one was lost is a daemon
        // serving something again, so the latch is a statement about
        // the set as it is now.
        self.exhausted.send_replace(false);
        let stopping = live
            .networks
            .entry(network.to_owned())
            .or_insert_with(|| watch::channel(false).0)
            .subscribe();

        Serving {
            networks: Arc::clone(self),
            network: network.to_owned(),
            stopping,
        }
    }

    /// Watch for this daemon having no network left to serve.
    ///
    /// `None` where it serves none at all, which is the daemon asked
    /// for neither front-end: nothing can be lost, and the wait is
    /// meant to outlast everything else the daemon waits on.
    pub(crate) fn exhausted(&self) -> Option<watch::Receiver<bool>> {
        self.live().any.then(|| self.exhausted.subscribe())
    }

    /// Whether every network this daemon served has been lost, which
    /// is the stop that is a failure rather than a request.
    pub(crate) fn is_exhausted(&self) -> bool {
        *self.exhausted.borrow()
    }

    /// Stop serving `network`, whichever of its sockets was the cause.
    ///
    /// Telling its tasks is what closes its sockets: each returns, and
    /// a socket is dropped with the task that was reading it. Another
    /// of the same network's sockets reporting afterwards is the same
    /// loss rather than a second one, so the entry is what decides,
    /// and a network is counted out once.
    fn lost(&self, network: &str) {
        let mut live = self.live();

        let Some(stopping) = live.networks.remove(network) else {
            return;
        };

        // Replaced rather than sent, which a `watch` refuses once
        // every receiver has gone: a network whose tasks have all
        // returned is still a network that was lost, and what reads
        // these is the daemon's own wait and its exit status.
        stopping.send_replace(true);

        if live.networks.is_empty() {
            self.exhausted.send_replace(true);
        }
    }

    /// The live set, whatever a panic elsewhere left in it.
    ///
    /// A poisoned lock is another task having panicked while holding
    /// this one, and what it guards is a map of names and senders
    /// this task can still read. Refusing to close a network because
    /// a different task panicked would leave the port held on an
    /// interface nothing answers on, which is the state this exists to
    /// prevent.
    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Serving {
    /// The network, for the line a task logs about losing it.
    pub(crate) fn name(&self) -> &str {
        &self.network
    }

    /// Watch for this network no longer being served, which is one of
    /// its sockets having failed -- this task's own or another's.
    ///
    /// A receiver of its own for each caller, so that waiting on it
    /// borrows nothing another task needs. It reports a loss that
    /// happened before the wait began, because what it answers is
    /// whether the network is served and not whether it changed.
    pub(crate) fn stopping(&self) -> watch::Receiver<bool> {
        self.stopping.clone()
    }

    /// This network can no longer be served.
    pub(crate) fn lost(&self) {
        self.networks.lost(&self.network);
    }
}

#[cfg(test)]
mod tests {
    use super::Networks;

    /// Two networks, because one network cannot tell the rule that
    /// stops a network from the rule that stops the process: losing
    /// the only network does both at once.
    #[test]
    fn losing_one_network_leaves_the_other_served() {
        let networks = Networks::new();
        let alpha = networks.serving("alpha");
        let beta = networks.serving("beta");
        let gone = networks.exhausted().expect("a daemon serving two networks");

        alpha.lost();

        assert!(*alpha.stopping().borrow(), "alpha's tasks were not told");
        assert!(!*beta.stopping().borrow(), "beta's tasks were told as well");
        assert!(!*gone.borrow(), "the daemon gave up on one loss");
        assert!(!networks.is_exhausted());
    }

    #[test]
    fn losing_the_last_network_is_the_daemon_giving_up() {
        let networks = Networks::new();
        let alpha = networks.serving("alpha");
        let beta = networks.serving("beta");

        alpha.lost();
        beta.lost();

        assert!(networks.is_exhausted());
        assert!(
            *networks
                .exhausted()
                .expect("a daemon that was serving networks")
                .borrow()
        );
    }

    /// Every socket of a lost network reports, because each finds out
    /// for itself. The second report is the same loss and must not
    /// count a network out twice, which would say nothing was left
    /// while another network still was.
    #[test]
    fn a_network_lost_twice_is_lost_once() {
        let networks = Networks::new();
        let alpha = networks.serving("alpha");
        let _beta = networks.serving("beta");

        alpha.lost();
        alpha.lost();

        assert!(!networks.is_exhausted(), "beta was counted out by alpha");
    }

    /// The ordinary case this phase exists for: one namespace's
    /// network served by both front-ends, which is one network.
    #[test]
    fn both_front_ends_serving_one_network_share_its_signal() {
        let networks = Networks::new();
        let dhcp = networks.serving("alpha");
        let dns = networks.serving("alpha");

        dns.lost();

        assert!(*dhcp.stopping().borrow(), "DHCPv4's sockets were not told");
        assert!(networks.is_exhausted(), "one network was all there was");
    }

    #[test]
    fn a_daemon_serving_no_network_has_none_to_lose() {
        let networks = Networks::new();

        assert!(networks.exhausted().is_none());
        assert!(!networks.is_exhausted());
    }

    /// A socket can fail while the daemon is still assembling the
    /// future that waits for it, and a daemon that only watched for
    /// the change would then serve nothing while waiting for a loss
    /// that had already happened.
    #[test]
    fn a_loss_before_the_wait_began_is_not_missed() {
        let networks = Networks::new();
        let alpha = networks.serving("alpha");

        alpha.lost();

        assert!(
            *networks
                .exhausted()
                .expect("a daemon that was serving a network")
                .borrow()
        );
    }

    /// Front-ends start one after the other, so a loss while the
    /// second is still registering must not outlive the registration.
    #[test]
    fn a_network_registered_after_the_last_was_lost_is_served() {
        let networks = Networks::new();
        networks.serving("alpha").lost();
        assert!(networks.is_exhausted());

        let _beta = networks.serving("beta");

        assert!(!networks.is_exhausted(), "the latch outlived the loss");
        assert!(!*networks.exhausted().expect("serving").borrow());
    }
}
