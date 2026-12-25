//! The command line.
//!
//! There is no configuration file, and there will not be one: the
//! daemon is configured by these flags at start and by its API
//! afterwards. Every number it has is a flag with a default, and
//! `--help` is the reference for them.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use clap::{Args, Parser, Subcommand, ValueEnum};
use teneral_dhcp::datapath::UNNAMESPACED;

/// Where the one piece of durable state lives.
pub const DEFAULT_STORE: &str = "/var/lib/teneral/store.sqlite";

/// Where the one listener goes. The directory is the deployment's: a
/// unit with a runtime directory and a group is what makes it
/// reachable by the right people.
pub const DEFAULT_SOCKET: &str = "/run/teneral/teneral.sock";

/// An interface to serve a protocol on, and the namespace it is in.
///
/// Written `<namespace>/<ifname>`, or as a bare interface name for an
/// interface in no namespace of its own, which is attached under
/// `root`. Parsed here rather than looked up: an attachment is keyed
/// by both halves and there is no lookup by interface name alone, and
/// which namespace a privileged process enters is not something a
/// write to the store may decide.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServedInterface {
    /// The namespace the interface is named within.
    pub namespace: String,
    /// The interface's name inside that namespace.
    pub ifname: String,
}

impl FromStr for ServedInterface {
    type Err = String;

    /// Split on the first slash, which is unambiguous because the
    /// store refuses that character in both halves of an attachment's
    /// identity: `validate_name_part` in `teneral-store` rejects a
    /// slash in a namespace and in an interface name, so that `a/b`
    /// plus `c` and `a` plus `b/c` cannot become one event. A value
    /// therefore has at most one slash that separates anything, and a
    /// second one is part of neither name -- which is why this syntax
    /// can be added to a flag that already takes bare names without
    /// either form becoming ambiguous.
    ///
    /// Empty halves and a second slash are refused here rather than
    /// passed on, because the store holds no name that is empty or
    /// holds a slash: such a value could name no attachment, and a
    /// refusal naming the flag is worth more than a later complaint
    /// that no network has claimed an interface nobody could attach.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (namespace, ifname) = match value.split_once('/') {
            Some((namespace, ifname)) => (namespace, ifname),
            None => (UNNAMESPACED, value),
        };

        if namespace.is_empty() || ifname.is_empty() || ifname.contains('/') {
            return Err(format!(
                "{value:?} is not a namespace and an interface name joined by one slash: the \
                 store refuses an empty name and a slash in either half, so no attachment \
                 could be named by this"
            ));
        }

        Ok(ServedInterface {
            namespace: namespace.to_owned(),
            ifname: ifname.to_owned(),
        })
    }
}

impl fmt::Display for ServedInterface {
    /// As an operator writes it, which for `root` is the bare name:
    /// the two spellings name one attachment, and the bare one is what
    /// every invocation that names no namespace used before this form
    /// existed. A line about a namespaced interface gives both halves,
    /// because two namespaces each holding an `eth0` make the bare
    /// name useless on its own.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.namespace == UNNAMESPACED {
            write!(formatter, "{}", self.ifname)
        } else {
            write!(formatter, "{}/{}", self.namespace, self.ifname)
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    version,
    about = "A DHCP and DNS daemon for many networks in one process"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the daemon.
    Serve(ServeArgs),

    #[command(flatten)]
    Client(ClientCommand),
}

/// The daemon's flags.
#[derive(Debug, Args)]
pub struct ServeArgs {
    /// The database file, which is the only durable state. It is
    /// opened and migrated if it is there and created if it is not,
    /// but its directory is never created: a daemon pointed at a
    /// directory that is not there has been given the wrong path.
    #[arg(long, value_name = "PATH", default_value = DEFAULT_STORE)]
    pub store: PathBuf,

    /// The control socket, created at mode 0660. Its group is the
    /// deployment's to set; admin is a capability on a token rather
    /// than a second socket.
    #[arg(long, value_name = "PATH", default_value = DEFAULT_SOCKET)]
    pub socket: PathBuf,

    /// The most events of history kept. This is the operative bound: a
    /// consumer further behind than this resyncs rather than resumes.
    #[arg(long, value_name = "EVENTS", default_value_t = 50_000,
          value_parser = clap::value_parser!(u64).range(1..))]
    pub history_events: u64,

    /// The oldest an event of history may be, in seconds. The count
    /// above is the operative bound; this one is a ceiling on the log
    /// of a store where little happens. Six hours is tighter than the
    /// library's own default of a week, which keeps that log small and
    /// means a quiet deployment reaches the resync path at all rather
    /// than leaving it exercised only by the test suite. Evicting
    /// history a consumer could have resumed from is a cost, not a
    /// benefit: raise this where consumers are away for hours as a
    /// matter of course.
    #[arg(long, value_name = "SECONDS", default_value_t = 21_600,
          value_parser = clap::value_parser!(u64).range(1..))]
    pub history_age: u64,

    /// The most views of the store held at once. Each costs a thread
    /// for as long as it is held.
    #[arg(long, value_name = "N", default_value_t = 64,
          value_parser = clap::value_parser!(u64).range(1..))]
    pub max_live_views: u64,

    /// The most connections open at once. A connection is a task, so
    /// this is what stops an accept loop becoming unbounded memory.
    #[arg(long, value_name = "N", default_value_t = 256,
          value_parser = clap::value_parser!(u64).range(1..))]
    pub max_connections: u64,

    /// How often an open stream is sent a heartbeat, in seconds.
    #[arg(long, value_name = "SECONDS", default_value_t = 15,
          value_parser = clap::value_parser!(u64).range(1..))]
    pub heartbeat_seconds: u64,

    /// How often lapsed leases are swept, in seconds. A sweep turns
    /// each expiry into an event for a consumer watching the history
    /// and removes the row -- and that row is also what gives a
    /// returning client its old address back, so this interval is how
    /// long that stickiness lasts as well as how timely the event is.
    /// A day, because the stickiness is the half worth keeping:
    /// nothing in the store waits for the event, every read evaluates
    /// expiry itself, and the lapsed row is the only source of address
    /// stability this daemon has. Nothing is swept at startup.
    #[arg(long, value_name = "SECONDS", default_value_t = 86_400,
          value_parser = clap::value_parser!(u64).range(1..))]
    pub sweep_interval: u64,

    /// An interface to serve DHCPv4 on, repeatable, as
    /// `<namespace>/<ifname>` or as a bare name for the namespace
    /// `root`, which is where an interface in no namespace of its own
    /// is attached. It must already be attached to a network, and a
    /// pair no network has claimed is a refusal to start, as is a
    /// namespace that does not exist. With no interface named, this
    /// daemon serves no DHCP and binds no privileged port. Serving one
    /// needs CAP_NET_BIND_SERVICE for the port and CAP_NET_RAW for the
    /// reply to a client that has no address yet.
    #[arg(long, value_name = "[NAMESPACE/]IFNAME")]
    pub dhcp_interface: Vec<ServedInterface>,

    /// The port DHCPv4 is served on. The protocol's is 67 and a client
    /// cannot be told to use another, so this is here for a test that
    /// needs a port an unprivileged process may bind rather than as a
    /// second place to configure a deployment.
    #[arg(long, value_name = "PORT", default_value_t = 67,
          value_parser = clap::value_parser!(u16).range(1..))]
    pub dhcp_port: u16,

    /// An interface to serve DNS on, repeatable, as
    /// `<namespace>/<ifname>` or as a bare name for the namespace
    /// `root`, which is where an interface in no namespace of its own
    /// is attached. It must already be attached to a network, and a
    /// pair no network has claimed is a refusal to start, as is a
    /// namespace that does not exist. With no interface named, this
    /// daemon serves no DNS and binds no port. Serving one needs
    /// CAP_NET_BIND_SERVICE for the port and nothing else: there is no
    /// socket below the IP layer here, so this is less than serving
    /// DHCP needs.
    #[arg(long, value_name = "[NAMESPACE/]IFNAME")]
    pub dns_interface: Vec<ServedInterface>,

    /// The port DNS is served on, for UDP and TCP alike. The
    /// protocol's is 53 and a client cannot be told to use another, so
    /// this is here for a test that must not take a well-known port
    /// rather than as a second place to configure a deployment -- and
    /// not because the daemon may be unable to bind 53, which is what
    /// CAP_NET_BIND_SERVICE is for.
    #[arg(long, value_name = "PORT", default_value_t = 53,
          value_parser = clap::value_parser!(u16).range(1..))]
    pub dns_port: u16,
}

/// What every client subcommand shares.
#[derive(Debug, Args)]
pub struct ClientArgs {
    /// The daemon's control socket.
    #[arg(long, value_name = "PATH", default_value = DEFAULT_SOCKET)]
    pub socket: PathBuf,

    /// Read the token's secret from the first line of standard input.
    /// Without this the secret is read from the TENERAL_TOKEN
    /// environment variable, and with neither the connection is made
    /// as the owning peer, which needs no token. There is no flag
    /// that takes the secret itself, because an argument is visible
    /// to every user on the machine in the process table.
    #[arg(long)]
    pub token_stdin: bool,
}

/// The subcommands that talk to a running daemon.
#[derive(Debug, Subcommand)]
pub enum ClientCommand {
    /// Read one resource.
    Get {
        #[command(flatten)]
        connection: ClientArgs,
        #[command(subcommand)]
        resource: Resource,
    },

    /// Read every resource of one kind that is in reach.
    List {
        #[command(flatten)]
        connection: ClientArgs,
        #[command(subcommand)]
        collection: Collection,
    },

    /// Ask a question whose answer the asking does not name: which
    /// network has claimed an interface, or what a client presenting
    /// an identity is matched by and holds.
    Lookup {
        #[command(flatten)]
        connection: ClientArgs,
        #[command(subcommand)]
        query: Query,
    },

    /// Ask what an identity on an interface would be answered with,
    /// and what was considered on the way.
    Explain {
        #[command(flatten)]
        connection: ClientArgs,
        /// The namespace the interface is in.
        namespace: String,
        /// The interface's name.
        ifname: String,
        #[command(flatten)]
        identity: PresentsArgs,
    },

    /// Print a network's digest, which changes when its configuration
    /// changes. It is opaque: compare two for equality and nothing
    /// else.
    Digest {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
    },

    /// Show the daemon's own view of itself.
    Diagnostics {
        #[command(flatten)]
        connection: ClientArgs,
    },

    /// Create a network, which is what every other resource is keyed
    /// by. It starts with the schema's default lease time.
    CreateNetwork {
        #[command(flatten)]
        connection: ClientArgs,
        name: String,
    },

    /// Set what a network configures: its lease time, and whether it
    /// accepts the name a client asks to be called.
    UpdateNetwork {
        #[command(flatten)]
        connection: ClientArgs,
        name: String,
        /// The whole new lease time in seconds, rather than a change
        /// to the old one.
        #[arg(value_name = "SECONDS")]
        lease_seconds: i64,
        /// Accept the name a DHCP client asks to be known by, and
        /// publish it in this network's zones where nothing of higher
        /// standing holds it. Off unless this flag is given, which is
        /// also what omitting it means: this operation sets the whole
        /// of what the network configures, so a caller changing the
        /// lease time alone passes the flag back as it found it.
        #[arg(long)]
        accept_client_names: bool,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Delete a network.
    DeleteNetwork {
        #[command(flatten)]
        connection: ClientArgs,
        name: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Claim an interface for a network, so that a request arriving on
    /// it is answered from that network.
    AttachInterface {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        /// The namespace the interface is in. An interface in no
        /// namespace at all is attached under `root`.
        namespace: String,
        ifname: String,
    },

    /// Give an interface back, so that nothing answers on it.
    DetachInterface {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        namespace: String,
        ifname: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Configure a span of addresses a network may give out.
    CreateAddressRange {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        name: String,
        /// The lowest address in the span, which is in it.
        first: String,
        /// The highest address in the span, which is also in it: both
        /// ends are inclusive, as an operator writes a pool.
        last: String,
    },

    /// Move a range's ends, both of them, to where they should now be.
    UpdateAddressRange {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        name: String,
        /// The lowest address in the span, which is in it.
        first: String,
        /// The highest address in the span, which is also in it.
        last: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Delete a range, which leaves the leases taken from it alone.
    DeleteAddressRange {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        name: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Configure a network's answer for one client.
    CreateBinding {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        /// client-id, duid-iaid, mac, user-class or vendor-class.
        kind: String,
        value: String,
        address: String,
        #[command(flatten)]
        naming: HostnameArgs,
        /// Take the lease holding this address away from its holder as
        /// part of writing the binding, if that lease still carries
        /// this id. It is a lease's `lease_id` from `get lease` and
        /// not its position: the id changes when and only when the
        /// address changes holder, so a renewal in between does not
        /// invalidate the instruction and a reassignment does. Without
        /// it a lease in the way is reported rather than taken.
        #[arg(long, value_name = "EPOCH:SEQUENCE")]
        revoke_lease: Option<String>,
    },

    /// Change the address or the name a binding answers with. Its
    /// selector cannot change, that being the binding's identity.
    UpdateBinding {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        /// client-id, duid-iaid, mac, user-class or vendor-class.
        kind: String,
        value: String,
        address: String,
        #[command(flatten)]
        naming: HostnameArgs,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Delete a binding, which leaves any lease on its address alone.
    DeleteBinding {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        /// client-id, duid-iaid, mac, user-class or vendor-class.
        kind: String,
        value: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Make a network authoritative for a suffix, publishing the
    /// records inside it with one TTL.
    CreateZone {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        /// The suffix, without a trailing dot. The same suffix in
        /// another network is a different zone and the ordinary case.
        suffix: String,
        /// How long a resolver may cache a record this zone publishes,
        /// in seconds. Zero is a TTL and not an unset value: it is the
        /// honest answer for a record that may stop being true between
        /// one query and the next.
        #[arg(value_name = "SECONDS")]
        ttl_seconds: i64,
    },

    /// Change how long a zone's records may be cached. It is the only
    /// part of a zone that is not its identity, so it is the only
    /// update any of these three resources has.
    UpdateZone {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        suffix: String,
        #[arg(value_name = "SECONDS")]
        ttl_seconds: i64,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Stop a network being authoritative for a suffix. A zone with
    /// records still inside it is refused rather than emptied, and the
    /// refusal names one of them.
    DeleteZone {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        suffix: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Write a name into whichever of a network's zones it falls
    /// inside. A name inside none of them is refused, because a record
    /// no query could reach is an answer that is silently never given.
    CreateStaticRecord {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        /// The whole owner name, not a label relative to a zone.
        name: String,
        #[command(flatten)]
        record: RecordArgs,
    },

    /// Remove one record. The whole of its identity is named because
    /// the whole of a record is its identity: one name legitimately
    /// holds several, and "the record for this name" would be several.
    DeleteStaticRecord {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        name: String,
        #[command(flatten)]
        record: RecordArgs,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Have a network forward the queries it is not authoritative for
    /// to a resolver. A network with none of these forwards nowhere,
    /// which is the whole of the switch.
    CreateUpstreamResolver {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        /// The resolver's address. It is reached on the protocol's own
        /// port; there is nothing here that says otherwise.
        address: String,
    },

    /// Stop a network forwarding to a resolver. Removing the last one
    /// is how a network stops forwarding at all.
    DeleteUpstreamResolver {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        address: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Say what a network answers one DHCP option with, where it
    /// answers nothing of its own today. A code it already answers for
    /// is a conflict naming the value it answers with: change that
    /// value rather than adding a second answer for one code.
    CreateDhcpOption {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        #[command(flatten)]
        option: OptionArgs,
        #[command(flatten)]
        value: OptionValueArgs,
    },

    /// Change the value a network answers one DHCP option with. The
    /// value is the only part of the resource that is not its
    /// identity, so it is the only part this changes.
    UpdateDhcpOption {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        #[command(flatten)]
        option: OptionArgs,
        #[command(flatten)]
        value: OptionValueArgs,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Stop a network answering for one DHCP option. The code goes
    /// back to whatever the daemon derives, which for the router and
    /// the domain name server is the address of the interface a
    /// request arrived on and for every other code is nothing at all.
    DeleteDhcpOption {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        #[command(flatten)]
        option: OptionArgs,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Have a network send a name, and every name beneath it, to a
    /// resolver instead of answering it out of its own zone. A name
    /// inside none of the network's zones is refused, and so is a name
    /// that is a zone's own suffix, which would cover the zone entire.
    ///
    /// A row written while the daemon is running has no handler until
    /// the daemon restarts, as a zone and a resolver have none: the
    /// daemon's startup line names the forwarded names it started
    /// with, which is how a daemon that knows about a row is told from
    /// one that does not.
    CreateForwardName {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        /// The whole owner name, not a label relative to a zone. An
        /// underscore is allowed in it, this being a name rather than
        /// a host name.
        name: String,
        /// The resolver that name is sent to, reached on the protocol's
        /// own port. The same name sent to a second resolver is a
        /// second row rather than a conflict.
        address: String,
    },

    /// Stop a network sending a name to a resolver. Removing the last
    /// row of a name gives the name back to the zone that publishes
    /// it, when the daemon next restarts.
    DeleteForwardName {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        name: String,
        address: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Take a lease away from the client holding it. It is the only
    /// write to a lease there is: a lease is made by the daemon
    /// answering a client, so one cannot be invented here.
    RevokeLease {
        #[command(flatten)]
        connection: ClientArgs,
        network: String,
        address: String,
        #[command(flatten)]
        position: ExpectedArgs,
    },

    /// Mint a token and print its secret, once. Needs the admin
    /// capability or the owning peer, and cannot mint more than the
    /// minter holds.
    MintToken {
        #[command(flatten)]
        connection: ClientArgs,
        /// A name for the token, for a person to recognise it by.
        name: String,
        #[command(flatten)]
        reach: ReachArgs,
        /// A capability the token holds. Repeat it for each.
        #[arg(long = "capability", value_enum, required = true)]
        capabilities: Vec<CapabilityArg>,
    },

    /// Delete a token, which cannot be presented again afterwards.
    /// Needs the admin capability or the owning peer, and reaches only
    /// a token whose scope lies inside the caller's.
    DeleteToken {
        #[command(flatten)]
        connection: ClientArgs,
        /// The token's id, from `list tokens` or from the mint that
        /// made it.
        id: String,
    },

    /// Replace the epoch, so that every consumer holding a position
    /// resyncs. Needs the admin capability or the owning peer.
    MintEpoch {
        #[command(flatten)]
        connection: ClientArgs,
    },

    /// Print events as they arrive, until the daemon ends the stream
    /// or this is interrupted.
    Watch {
        #[command(flatten)]
        connection: ClientArgs,
        #[command(flatten)]
        reach: ReachArgs,
        /// Only these kinds of resource. Repeat it for each; with none,
        /// every kind.
        #[arg(long = "kind", value_enum)]
        kinds: Vec<KindArg>,
        /// Resume after this position, as EPOCH:SEQUENCE, rather than
        /// starting with a snapshot.
        #[arg(long, value_name = "EPOCH:SEQUENCE")]
        after: Option<String>,
    },
}

/// Which networks a token or a watch reaches.
#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub struct ReachArgs {
    /// A network it reaches. Repeat it for each.
    #[arg(long = "network", value_name = "NAME")]
    pub networks: Vec<String>,

    /// Every network, including ones created later.
    #[arg(long)]
    pub every_network: bool,
}

/// The position a write expects the resource to already be at.
///
/// Required rather than optional on every command that takes one. A
/// write without it is refused by the daemon, so a flag that could be
/// left off would only move that refusal from the command line to the
/// socket.
#[derive(Debug, Args)]
pub struct ExpectedArgs {
    /// The position the resource is expected to be at, as
    /// EPOCH:SEQUENCE. It is the `cursor` of a `get` or a `list` of
    /// that resource, and the write is refused if the resource has
    /// moved on since -- which is what stops two writers computing a
    /// new value from the same stale read.
    #[arg(long, value_name = "EPOCH:SEQUENCE")]
    pub expected: String,
}

/// What a client presents, for the questions asked about an identity
/// rather than about a key.
#[derive(Debug, Args)]
pub struct PresentsArgs {
    /// One thing the client presents, as KIND=VALUE where KIND is
    /// client-id, duid-iaid, mac, user-class or vendor-class.
    /// Repeat it for each.
    #[arg(long = "present", value_name = "KIND=VALUE", required = true)]
    pub presents: Vec<String>,
}

/// The name a binding contributes to its network's zones.
#[derive(Debug, Args)]
pub struct HostnameArgs {
    /// The name this binding contributes, if the operator gives it
    /// one. Leaving the flag off and passing it empty are different
    /// states of the binding rather than two spellings of one.
    #[arg(long, value_name = "NAME")]
    pub hostname: Option<String>,
}

/// Which DHCP option a command is about.
///
/// Its own type because it appears on four subcommands and the
/// spelling is worth explaining once: the name rather than the number,
/// as a record's type and a selector's kind are names, and the number
/// is in the help beside each name because that is what the
/// configuration grammars this replaces are written in.
#[derive(Debug, Args)]
pub struct OptionArgs {
    /// The option, by name: `router`, `time-server`,
    /// `domain-name-server`, `ntp-server`, `netbios-name-server`,
    /// `domain-search` or `classless-static-route`. A code this build
    /// cannot write into an answer is refused here rather than on the
    /// socket.
    #[arg(value_name = "CODE")]
    pub code: String,
}

/// The value a network answers an option with.
///
/// Separate from [`OptionArgs`] because the two writes carry it and
/// the read and the removal do not.
#[derive(Debug, Args)]
pub struct OptionValueArgs {
    /// The value, as a comma-separated list: dotted quads for the five
    /// codes that carry addresses, domain names for `domain-search`,
    /// and `<prefix-length>,<destination>,<router>` routes separated
    /// by semicolons for `classless-static-route` -- where a prefix
    /// length of zero is the default route, as in `0,0.0.0.0,10.0.0.1`.
    /// A value that cannot be encoded for its code is refused, and so
    /// is one whose encoding exceeds the single octet an option's
    /// length travels in.
    #[arg(value_name = "VALUE")]
    pub value: String,
}

/// What a record says, which is the rest of its identity beside its
/// name.
///
/// The two travel together on every command that names a record,
/// because a type without its data names a set of records rather than
/// one: a name legitimately holds several.
#[derive(Debug, Args)]
pub struct RecordArgs {
    /// The record's type: `a`, `cname` or `txt`. A type this build
    /// does not serve is refused here rather than on the socket.
    #[arg(value_name = "TYPE")]
    pub record_type: String,

    /// The record's data in the form it is written: a dotted quad for
    /// `a`, a domain name for `cname`, and for `txt` the record's
    /// character-strings -- one string written plainly, or several
    /// written in quotes and separated by spaces, as in `"one" "two"`,
    /// which is one record holding two strings rather than two
    /// records.
    #[arg(value_name = "RDATA")]
    pub rdata: String,
}

/// The collections `list` reads.
///
/// Each is a sequence of answers ended by a marker rather than one
/// message holding a list, so what is printed is one resource per
/// answer and then the count the marker carries.
#[derive(Debug, Subcommand)]
pub enum Collection {
    /// Every network in reach. The one listing that names no network,
    /// being filtered to what the caller may see rather than refused.
    Networks,
    /// Every interface a network has claimed.
    Attachments { network: String },
    /// Every range a network may give addresses out of.
    AddressRanges { network: String },
    /// Every binding an operator configured in a network.
    Bindings { network: String },
    /// Every lease in a network, the expired ones included; each says
    /// whether it had expired when it was read.
    Leases { network: String },
    /// Every zone a network publishes, most specific first.
    Zones { network: String },
    /// Every record an operator wrote into a network's zones.
    StaticRecords { network: String },
    /// Every resolver a network forwards to. None of them is the
    /// configuration that does not forward.
    UpstreamResolvers { network: String },
    /// Every DHCP option a network answers a configured value for,
    /// lowest code first. None of them is the configuration that
    /// derives every value from the arrival interface.
    DhcpOptions { network: String },
    /// Every name a network sends to a resolver instead of answering
    /// out of its own zone.
    ForwardNames { network: String },
    /// Every token whose scope lies inside the caller's. Never carries
    /// a secret.
    Tokens,
}

/// The questions `lookup` asks.
///
/// They are not `get` because the request does not name what comes
/// back: the answer is resolved from an interface or matched against an
/// identity, and which resource it turns out to be is the point of
/// asking.
#[derive(Debug, Subcommand)]
pub enum Query {
    /// Which network has claimed an interface. A caller whose scope
    /// does not reach the answer is refused exactly as it would be for
    /// an interface no network has claimed.
    InterfaceOwner { namespace: String, ifname: String },

    /// Which binding applies to a client presenting this identity. The
    /// answer names the selector that matched, so an operator who
    /// configured one reservation and is told another matched has
    /// found a precedence problem.
    Binding {
        network: String,
        #[command(flatten)]
        identity: PresentsArgs,
    },

    /// The same question asked the way a packet arrives: a client on
    /// an interface, inside the network the caller believes that
    /// interface belongs to. The two can disagree, and a request where
    /// they do is refused and counted.
    BindingOnInterface {
        namespace: String,
        ifname: String,
        network: String,
        #[command(flatten)]
        identity: PresentsArgs,
    },

    /// What this client holds in this network, which is a list: a
    /// client may legitimately hold an address in each of several
    /// networks.
    LeasesHeldBy {
        network: String,
        #[command(flatten)]
        identity: PresentsArgs,
    },
}

/// The resources `get` reads.
#[derive(Debug, Subcommand)]
pub enum Resource {
    /// A network.
    Network { name: String },
    /// An interface's attachment to a network.
    Attachment {
        network: String,
        namespace: String,
        ifname: String,
    },
    /// A named range of addresses.
    AddressRange { network: String, name: String },
    /// The binding for a selector.
    Binding {
        network: String,
        /// client-id, duid-iaid, mac, user-class or vendor-class.
        kind: String,
        value: String,
    },
    /// The lease on an address.
    Lease { network: String, address: String },
    /// A zone, by the suffix that is its identity in its network.
    Zone { network: String, suffix: String },
    /// One record an operator wrote, by the whole of its identity.
    StaticRecord {
        network: String,
        name: String,
        #[command(flatten)]
        record: RecordArgs,
    },
    /// One resolver a network forwards to.
    UpstreamResolver { network: String, address: String },
    /// What a network answers one DHCP option with. A code it
    /// configures no value for is no such resource: what a client is
    /// told for it is the daemon's own derivation, which is not a
    /// resource and has no position to answer with.
    DhcpOption {
        network: String,
        #[command(flatten)]
        option: OptionArgs,
    },
    /// One name a network sends to one resolver. Both halves of the
    /// identity are named because one name may be sent to several.
    ForwardName {
        network: String,
        name: String,
        address: String,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum CapabilityArg {
    Read,
    Write,
    Watch,
    Admin,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum KindArg {
    Network,
    Attachment,
    AddressRange,
    Binding,
    Lease,
    Zone,
    StaticRecord,
    UpstreamResolver,
    DhcpOption,
    ForwardName,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Command, ServedInterface, UNNAMESPACED};

    /// The pair an operator wrote, as the flag parsed it.
    fn served(arguments: &[&str]) -> Vec<ServedInterface> {
        let mut flagged = vec!["teneral", "serve"];
        for argument in arguments {
            flagged.push("--dhcp-interface");
            flagged.push(argument);
        }

        match Cli::parse_from(flagged).command {
            Command::Serve(args) => args.dhcp_interface,
            Command::Client(_) => unreachable!("serve was asked for"),
        }
    }

    #[test]
    fn a_bare_interface_name_is_in_the_namespace_root() {
        assert_eq!(
            served(&["eth0"]),
            [ServedInterface {
                namespace: UNNAMESPACED.to_owned(),
                ifname: "eth0".to_owned(),
            }]
        );
    }

    /// Two networks, one interface name: the pair is what tells them
    /// apart, and an attachment is keyed by both halves, so a parser
    /// that kept only the interface would send both networks' requests
    /// to one attachment's configuration.
    #[test]
    fn two_namespaces_each_holding_one_name_are_two_interfaces() {
        assert_eq!(
            served(&["ns-gw1/eth0", "ns-gw2/eth0"]),
            [
                ServedInterface {
                    namespace: "ns-gw1".to_owned(),
                    ifname: "eth0".to_owned(),
                },
                ServedInterface {
                    namespace: "ns-gw2".to_owned(),
                    ifname: "eth0".to_owned(),
                },
            ]
        );
    }

    /// The first slash and not the last. Both halves are unambiguous
    /// because the store refuses a slash in either, so a value with a
    /// second one names no attachment and is refused rather than read
    /// as a name holding a slash.
    #[test]
    fn a_value_the_store_could_not_have_named_is_refused() {
        for value in ["", "/eth0", "ns-gw1/", "ns-gw1/sub/eth0"] {
            let refused = value.parse::<ServedInterface>();

            assert!(refused.is_err(), "{value:?} was accepted: {refused:?}");
        }
    }

    /// The bare spelling and the explicit one name one attachment, so
    /// a line about an unnamespaced interface reads as it did before
    /// this form existed and a namespaced one carries both halves.
    #[test]
    fn a_pair_is_written_the_way_an_operator_writes_it() {
        let [root, named] = ["root/eth0", "ns-gw1/eth0"]
            .map(|value| value.parse::<ServedInterface>().expect("a pair"));

        assert_eq!(root.to_string(), "eth0");
        assert_eq!(named.to_string(), "ns-gw1/eth0");
    }
}
