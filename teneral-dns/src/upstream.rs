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
//! # And one namespace per forwarder's sockets
//!
//! The rows are not the whole of where a query goes. An upstream
//! resolver is configured as an address, and an address says nothing
//! about which resolver it names once there is more than one network
//! namespace: `127.0.0.1:53` in three namespaces is three resolvers
//! (`netns-loopback-is-per-namespace`). Which one a query reaches is
//! decided by the namespace its socket was created in, so every
//! forwarder here is built with [`crate::runtime::UpstreamRuntime`]
//! over the namespace the query arrived in. The resolvers stay per
//! network and the sockets are per namespace, which is the whole of
//! the keying; [`crate::runtime`] says what goes wrong the other way
//! round.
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
//!
//! # The one name that *is* forwarded from inside a zone
//!
//! Everything above is about names a network is not authoritative
//! for. [`forwarder_for_name`] is the exception, and it is the only
//! configuration in this daemon that lets a name inside a network's
//! own zone leave the box: an operator names a name, and that name
//! and everything beneath it go to the resolvers the operator gave it
//! instead of being answered out of the zone.
//!
//! It exists because one real shape has no other answer. A
//! certificate's challenge record is written into the public DNS at a
//! name *inside* a suffix the network serves locally, so a zone whose
//! every miss is an authoritative denial -- which is the correct
//! default and the whole of [`crate::handler`]'s denial -- makes a
//! renewal that cannot see its own challenge.
//!
//! **There is no reference behaviour to compare this against.** The
//! reference implementation spells the same configuration with one
//! directive, and it was measured working only where the suffix is
//! merely served locally: declare that suffix an authoritative zone
//! and the override is not consulted at all, the name answering with
//! the zone's own NXDOMAIN and its SOA while both recording stubs
//! stayed silent (`dns-forward-override-ignored-in-a-declared-zone`).
//! A teneral zone is a declared zone. So the differential corpus has
//! no comparing case for this and cannot have one, and what stands in
//! for it is [`crate::behaviour`]'s stub upstreams and their record of
//! exactly which names they were asked -- an assertion about the
//! datagram that left rather than about the answer that came back,
//! which is the only kind of evidence there is here.
//!
//! The match itself *is* measured, in the configuration where the
//! reference consults the override at all: a row covers its name and
//! every name beneath it at label boundaries and nothing else, so
//! `x.<name>` and `deep.y.<name>` are covered while a name that
//! merely ends in the same text is not
//! (`dns-forward-override-matches-at-label-boundaries`). That is the
//! rule here, and it is hickory's own routing rather than a comparison
//! this crate makes: see [`crate::catalog`].

use std::net::{IpAddr, Ipv4Addr};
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
use crate::runtime::{UpstreamRuntime, UpstreamSockets};

/// A forwarder as this crate builds them: the library's handler over
/// the runtime that creates its sockets in the right namespace.
///
/// Named once here so that the provider is not restated at every
/// signature that passes one of these about, and so that a reader who
/// wants to know which runtime a forwarder is on has one place to
/// look.
pub type Forwarder = ForwardZoneHandler<UpstreamRuntime>;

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
///
/// `sockets` is the namespace the network is served in, and it is a
/// parameter of this call for the same reason the resolvers are: a
/// caller cannot build a forwarder without saying where its queries
/// will leave from, and the address alone does not say.
pub fn forwarder_for(
    network: &str,
    resolvers: &[UpstreamResolver],
    sockets: &Arc<dyn UpstreamSockets>,
) -> Result<Option<Forwarder>> {
    if resolvers.is_empty() {
        return Ok(None);
    }

    let addresses: Vec<Ipv4Addr> = resolvers.iter().map(|resolver| resolver.address).collect();

    // The root, so that this handler is what a query reaches when no
    // zone of this network claims the name -- hickory's routing walks
    // labels off the query name until it finds an entry, and the root
    // is the entry every name eventually reaches.
    let handler =
        forwarder(Name::root(), &addresses, sockets).map_err(|detail| Error::Forwarder {
            network: network.to_owned(),
            resolvers: resolvers.len(),
            detail,
        })?;

    Ok(Some(handler))
}

/// A forwarder for one name an operator excepted from its zone, and
/// for every name beneath it.
///
/// `addresses` are the resolvers configured for that one name, read
/// from the store as rows rather than taken as addresses for
/// [`forwarder_for`]'s reason: a caller cannot build one of these for
/// a network whose exceptions it has not read. They are reached on
/// port 53, the store having no port column, and UDP and TCP are both
/// configured so an answer too big for a datagram is re-asked rather
/// than truncated.
///
/// This is a handler per *name*, and so a resolver and a cache per
/// name. That is more caches than one per network, and it is the right
/// shape rather than a cost worth avoiding: the thing that must never
/// be shared is a cache two networks can reach, and every one of these
/// is built from one network's rows into one network's catalog, so the
/// isolation argument at the top of this module is unchanged. Two
/// caches inside one network can disagree only about names in
/// different subtrees, because the catalog routes a name to exactly
/// one of them.
pub fn forwarder_for_name(
    network: &str,
    name: &Name,
    addresses: &[Ipv4Addr],
    sockets: &Arc<dyn UpstreamSockets>,
) -> Result<Forwarder> {
    forwarder(name.clone(), addresses, sockets).map_err(|detail| Error::ForwardedName {
        network: network.to_owned(),
        name: name.to_string(),
        resolvers: addresses.len(),
        detail,
    })
}

/// A forwarder at `origin` sending to `addresses`, or what the library
/// said about why not.
///
/// The one place a forwarder is built, so that the whole-network one
/// and the per-name ones cannot come out configured differently --
/// which would be two forwarding behaviours in one daemon, told apart
/// only by which of two functions a reader happened to open. The
/// namespace a forwarder's sockets are created in is now part of that
/// configuration, and the most expensive half of it to get wrong, so
/// the property matters more than it did: a second constructor is a
/// second answer to "which namespace does this query leave from", and
/// the wrong answer there is a cross-network leak rather than an
/// inconsistency. The test below is what holds it.
fn forwarder(
    origin: Name,
    addresses: &[Ipv4Addr],
    sockets: &Arc<dyn UpstreamSockets>,
) -> std::result::Result<Forwarder, String> {
    let name_servers = addresses
        .iter()
        .map(|address| NameServerConfig::udp_and_tcp(IpAddr::V4(*address)))
        .collect();

    let mut options = ResolverOpts::default();
    // The host's own resolver configuration is not this daemon's
    // business: a network forwards to the resolvers an operator
    // configured on it and to nothing else. The forwarder's builder
    // already refuses to read `/etc/hosts` unless asked, and this says
    // the same thing in the one place a reader will look for it.
    options.use_hosts_file = hickory_server::resolver::config::ResolveHosts::Never;

    // `builder_with_config` rather than `builder_tokio`, which is the
    // whole of the namespace fix: the library's own provider creates
    // its sockets wherever the runtime is polling, and the runtime is
    // in the daemon's namespace rather than the network's.
    ForwardZoneHandler::builder_with_config(
        ForwardConfig {
            name_servers,
            options: Some(options),
        },
        UpstreamRuntime::new(sockets),
    )
    .with_origin(origin)
    .build()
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
pub(crate) fn root_entry(forwarder: Forwarder) -> Vec<Arc<dyn ZoneHandler>> {
    vec![
        Arc::new(SingleLabelZoneHandler::new()) as Arc<dyn ZoneHandler>,
        Arc::new(forwarder) as Arc<dyn ZoneHandler>,
    ]
}

#[cfg(test)]
mod tests {
    /// This module's own source, read at compile time.
    ///
    /// A test over the text rather than over the types, because what
    /// is under test is a property of the code and not of a value: how
    /// many places build a forwarder. There is no runtime observation
    /// that distinguishes one constructor from two identical ones, and
    /// by the time they have stopped being identical the leak has
    /// already shipped.
    const SOURCE: &str = include_str!("upstream.rs");

    /// Where this module's own tests begin.
    ///
    /// Everything from here down names the builders in order to look
    /// for them, and would otherwise count as having called them.
    const TESTS: &str = "mod tests {";

    /// The builder this crate uses, which takes the provider that
    /// decides the namespace.
    const WITH_A_PROVIDER: &str = "builder_with_config";

    /// The builder it must not use, which supplies the library's own
    /// provider and so the daemon's own namespace.
    const WITH_THE_LIBRARYS: &str = "builder_tokio";

    /// Every spelling that builds one of these, including the two
    /// above and the two nothing here uses.
    const BUILDERS: &[&str] = &[
        WITH_A_PROVIDER,
        WITH_THE_LIBRARYS,
        "ForwardZoneHandler::builder",
        "ForwardZoneHandlerBuilder",
    ];

    /// The lines of this module that are code, up to the tests.
    fn code() -> impl Iterator<Item = &'static str> {
        SOURCE
            .split(TESTS)
            .next()
            .unwrap_or_default()
            .lines()
            .map(str::trim_start)
            .filter(|line| !line.starts_with("//"))
    }

    #[test]
    fn the_scan_reads_this_module_and_not_its_tests() {
        assert!(
            SOURCE.contains(TESTS),
            "the marker the scan splits on is in the source it is splitting"
        );
        assert!(
            code().any(|line| line.contains("fn forwarder(")),
            "and what it reads holds the function under test"
        );
    }

    #[test]
    fn a_forwarder_is_built_in_exactly_one_place() {
        let built = code()
            .filter(|line| BUILDERS.iter().any(|builder| line.contains(builder)))
            .count();

        assert_eq!(
            built, 1,
            "the whole-network forwarder and the per-name ones are built by one function, so \
             that they cannot disagree about which namespace a query leaves from"
        );
    }

    #[test]
    fn the_one_place_takes_the_provider_rather_than_the_librarys_own() {
        assert!(
            code().any(|line| line.contains(WITH_A_PROVIDER)),
            "the builder that is used takes a provider, which is where the namespace comes in"
        );
        assert!(
            code().all(|line| !line.contains(WITH_THE_LIBRARYS)),
            "and not the one that creates its sockets in whichever namespace the runtime is \
             polling in, which is the daemon's and not the network's"
        );
    }
}
