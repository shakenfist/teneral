//! What a network forwards, and the one name it will not.
//!
//! # One forwarder per network, and never one shared
//!
//! A forwarder holds a resolver, and a resolver holds a cache keyed by
//! name. That cache is this front-end's most dangerous piece of shared
//! state, because the leak it would produce is invisible to every other
//! mechanism here: the catalogs are per network, the zone handlers
//! carry their network as a field and the store refuses a row from
//! another network, and a cache behind all of that would still answer
//! `printer.lan` in the second network with whatever the first
//! network's upstream said. A split-horizon name legitimately resolves
//! differently in two networks -- that is most of what makes two
//! networks two networks -- so a shared cache is not a performance
//! choice with a caveat, it is a cross-network answer with a delay on
//! it.
//!
//! So [`forwarder_for`] builds one forwarder per network, from that
//! network's own rows, and nothing in this crate holds a resolver that
//! more than one network can reach. The test that fails if that ever
//! changes is two networks whose upstreams answer one name differently.
//!
//! # What a network with no upstreams does
//!
//! Nothing. There is no forwarder, nothing is registered at the root of
//! its catalog, and a name outside its zones is REFUSED by the catalog
//! itself -- which is the honest answer: the daemon is not a recursive
//! resolver for that name and has been configured not to be. SERVFAIL
//! would claim a failure where there is a policy, and a client retrying
//! a SERVFAIL retries forever. The reference implementation was
//! measured answering REFUSED in the same configuration
//! (`dns-no-upstream-answers-refused`), with its own names still
//! answered authoritatively alongside.
//!
//! That measurement also carries an EDNS Extended DNS Error of 14,
//! "Not Ready", which turns a refusal into a diagnosable one. This
//! front-end does not emit it, and the reason is the library rather
//! than the choice: `hickory-proto` 0.26.4's `EdnsOption` has no
//! variant for an extended error at all, and the response's EDNS record
//! is built inside the catalog from the request's own -- a zone handler
//! returns records and a response code and has no reach into it. The
//! only way through would be to wrap the server's response handler and
//! rebuild each message on the way out, which is a great deal of
//! machinery for one diagnostic.
//!
//! # What is not forwarded even where there is a forwarder
//!
//! A single-label name, which is [`SingleLabelZoneHandler`]. The
//! reverse rules are in [`crate::reverse`].

use std::net::IpAddr;
use std::sync::Arc;

use hickory_server::proto::op::ResponseCode;
use hickory_server::proto::rr::{LowerName, Name, RecordType, TSigResponseContext};
use hickory_server::resolver::config::{NameServerConfig, ResolverOpts};
use hickory_server::server::{Request, RequestInfo};
use hickory_server::store::forwarder::{ForwardConfig, ForwardZoneHandler};
use hickory_server::zone_handler::{
    AuthLookup, AxfrPolicy, LookupControlFlow, LookupError, LookupOptions, ZoneHandler, ZoneType,
};
use teneral_store::UpstreamResolver;

use crate::error::{Error, Result};

/// A forwarder for `network`, or `None` where it forwards nowhere.
///
/// The resolvers are taken as rows read from the store rather than as
/// addresses, so a caller cannot build a forwarder for a network whose
/// upstreams it has not read; and they are read once, when the catalog
/// is built, which is the same bound the zone list has and for the same
/// reason -- what a query has to be *routed* by cannot be read after
/// the routing.
///
/// Every resolver is reached on port 53, because that is what the store
/// holds: an upstream resolver is keyed `(network, address)` and there
/// is no port column, a column for the one deployment that needs
/// otherwise being a column with no consumer. UDP and TCP are both
/// configured, UDP first, so that an answer which does not fit a
/// datagram can be re-asked over TCP rather than handed to the client
/// truncated.
pub fn forwarder_for(
    network: &str,
    resolvers: &[UpstreamResolver],
) -> Result<Option<ForwardZoneHandler>> {
    if resolvers.is_empty() {
        return Ok(None);
    }

    let name_servers = resolvers
        .iter()
        .map(|resolver| NameServerConfig::udp_and_tcp(IpAddr::V4(resolver.address)))
        .collect();

    let mut options = ResolverOpts::default();
    // The host's own resolver configuration is not this daemon's
    // business: a network forwards to the resolvers an operator
    // configured on it and to nothing else. The forwarder's builder
    // already refuses to read `/etc/hosts` unless asked, and this says
    // the same thing in the one place a reader will look for it.
    options.use_hosts_file = hickory_server::resolver::config::ResolveHosts::Never;

    let handler = ForwardZoneHandler::builder_tokio(ForwardConfig {
        name_servers,
        options: Some(options),
    })
    // The root, so that this handler is what a query reaches when no
    // zone of this network claims the name -- hickory's routing walks
    // labels off the query name until it finds an entry, and the root
    // is the entry every name eventually reaches.
    .with_origin(Name::root())
    .build()
    .map_err(|detail| Error::Forwarder {
        network: network.to_owned(),
        resolvers: resolvers.len(),
        detail,
    })?;

    Ok(Some(handler))
}

/// The rule that a name with no dot in it is not forwarded.
///
/// Registered at the root of a network's catalog *in front of* the
/// forwarder, and it does one thing: a query for a name of a single
/// label is denied here, and every other name is declined so that the
/// forwarder behind it answers.
///
/// A single-label name is a name a client's own resolver has not
/// qualified -- somebody typing a host name into a browser, or a
/// program looking up a name from a configuration file. It cannot be
/// answered by anything outside this link, because there is no
/// authority for it anywhere; forwarding it sends whatever the user
/// typed to the upstream resolver, which is both a leak and a query
/// that cannot succeed. The reference implementation forwards such a
/// name by default and has a switch that stops it
/// (`dns-single-label-forwarded-unless-refused`), with the client told
/// NXDOMAIN either way -- so the difference is invisible to the client
/// and visible only on the wire going out. Here there is no switch:
/// a single-label name is never forwarded.
///
/// The root itself is deliberately not covered. A query for `.` has no
/// labels rather than one, and is a legitimate recursive question about
/// the root zone.
pub struct SingleLabelZoneHandler {
    /// The root, which is where this is registered and what the trait
    /// hands out by reference.
    origin: LowerName,
}

impl SingleLabelZoneHandler {
    /// A guard sitting at the root of one network's catalog.
    pub fn new() -> Self {
        Self {
            origin: LowerName::new(&Name::root()),
        }
    }
}

impl Default for SingleLabelZoneHandler {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl ZoneHandler for SingleLabelZoneHandler {
    /// External, which is to say not an authority. That is the honest
    /// answer and it is also the measured one: this daemon is not the
    /// authority for the root, so its denial of `single.` goes out with
    /// the `aa` bit clear, as the reference implementation's did.
    fn zone_type(&self) -> ZoneType {
        ZoneType::External
    }

    fn axfr_policy(&self) -> AxfrPolicy {
        AxfrPolicy::Deny
    }

    fn origin(&self) -> &LowerName {
        &self.origin
    }

    async fn lookup(
        &self,
        name: &LowerName,
        _rtype: RecordType,
        _request_info: Option<&RequestInfo<'_>>,
        _lookup_options: LookupOptions,
    ) -> LookupControlFlow<AuthLookup> {
        if name.num_labels() == 1 {
            return LookupControlFlow::Continue(Err(LookupError::from(ResponseCode::NXDomain)));
        }

        // Declined rather than answered, which is what hands the query
        // to the next handler registered under this name -- the
        // forwarder. This handler is only ever registered in front of
        // one, because a chain whose every member declines is a
        // SERVFAIL.
        LookupControlFlow::Skip
    }

    async fn search(
        &self,
        request: &Request,
        lookup_options: LookupOptions,
    ) -> (LookupControlFlow<AuthLookup>, Option<TSigResponseContext>) {
        let request_info = match request.request_info() {
            Ok(info) => info,
            Err(error) => return (LookupControlFlow::Break(Err(error)), None),
        };

        let name = request_info.query.name();
        let rtype = request_info.query.query_type();

        (
            self.lookup(name, rtype, Some(&request_info), lookup_options)
                .await,
            None,
        )
    }

    async fn nsec_records(
        &self,
        _name: &LowerName,
        _lookup_options: LookupOptions,
    ) -> LookupControlFlow<AuthLookup> {
        LookupControlFlow::Continue(Ok(AuthLookup::Empty))
    }

    fn metrics_label(&self) -> &'static str {
        "teneral-single-label"
    }
}

/// The forwarder and the guard in front of it, as one catalog entry.
///
/// A list rather than two calls, because the order is the rule: the
/// guard declines what it does not deny, so the forwarder has to be
/// behind it and nothing may be behind the forwarder. Built here so
/// that the one place the order matters is the one place it is written.
pub(crate) fn root_entry(forwarder: ForwardZoneHandler) -> Vec<Arc<dyn ZoneHandler>> {
    vec![
        Arc::new(SingleLabelZoneHandler::new()) as Arc<dyn ZoneHandler>,
        Arc::new(forwarder) as Arc<dyn ZoneHandler>,
    ]
}
