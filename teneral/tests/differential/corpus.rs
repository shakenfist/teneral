//! The corpus: one directory per captured exchange.
//!
//! Each directory holds a `case.toml` describing the exchange and the
//! hex-text fixtures it names. Metadata on disk rather than in Rust
//! is what lets a capture run add a case by writing a directory, which
//! is how the cases for a front end will arrive: a lab deploy, a
//! capture, one directory per exchange.

use serde::Deserialize;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use teneral_store::RecordData;

/// The corpus path as a reader of a failure message should see it,
/// from the root of the repository.
pub const DIR_FROM_ROOT: &str = "teneral/tests/differential/corpus";

/// The file that makes a directory a case.
pub const METADATA: &str = "case.toml";

/// One captured exchange, as `case.toml` records it.
///
/// `deny_unknown_fields` so that a mistyped key is an error rather
/// than a field silently ignored -- including `provenence`, which
/// would otherwise leave a case citing nothing while looking as
/// though it cited something.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    /// What this exchange is, in a line.
    pub summary: String,
    /// The protocol these bytes are of, by the name a subject
    /// registers under in `subject.rs`.
    ///
    /// The harness refuses a case naming a protocol it has no subject
    /// for, which is the check that keeps a third protocol from being
    /// added by copying a second one's case and editing the strings: a
    /// case for a protocol nothing answers would have to arrive in the
    /// commit that registers the subject which answers it.
    ///
    /// It is a property of the case rather than of its `[comparison]`
    /// because it says what the fixtures *are*. A DHCPv4 fixture is a
    /// whole Ethernet frame and a DNS fixture is a DNS message, and
    /// which of the two a file holds is not a detail of how it is
    /// compared.
    pub protocol: String,
    /// The `docs/provenance.md` rows these bytes are evidence for, by
    /// row id. A case with none of them is an error.
    ///
    /// `default` so that a case which omits the key altogether is
    /// reported by the harness, which can say why a row is required
    /// and what to do about it, rather than by the deserializer,
    /// which can only say that a field is missing.
    #[serde(default)]
    pub provenance: Vec<String>,
    /// The captured request, as a fixture file beside `case.toml`.
    pub request: String,
    /// The captured reply, likewise -- absent where the capture
    /// recorded no reply at all.
    ///
    /// A silence is a measurement: four of the behaviours this corpus
    /// records are "the reference implementation did not answer
    /// this", and a case that could not say so would have to leave
    /// them out. The capture is what proves it: every frame that
    /// crossed the bridge for the seconds either side of the request
    /// is in the pcap the case names, and none of them is a reply.
    #[serde(default)]
    pub response: Option<String>,
    pub capture: Capture,
    pub network: Configuration,
    pub comparison: Comparison,
}

/// The configuration the capture was taken against.
///
/// Data rather than prose, because a reply is not a function of the
/// request alone. For DHCP the lease time, the mask and three of the
/// nine options an answer carries come from the network and the
/// interface; for DNS the whole answer does -- which names the server
/// holds, at which addresses, and how long a resolver may keep them.
/// A rig that fed a subject nothing but bytes could only ever compare
/// a reply nobody had configured. The harness builds a store from
/// this and asks the subject to answer the captured request against
/// it.
///
/// One table for both protocols rather than one per protocol,
/// because it describes a *network* and not a front-end: an operator
/// writes a network's zones and its ranges in the same place, and a
/// network whose shape depended on which front-end was asking would
/// be two configurations to keep in step. Each subject reads the part
/// it answers from and ignores the rest.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    /// The network the interface below belongs to.
    pub name: String,
    /// The interface the request arrived on, named within the
    /// namespace an interface in no namespace of its own is attached
    /// under. That namespace is not a field: there is one spelling of
    /// it and the front-end owns it.
    pub interface: String,
    /// The address that interface was observed to hold, which is the
    /// server identifier, the router and the nameserver.
    pub server_address: Ipv4Addr,
    /// The prefix beside it, in bits.
    pub prefix_length: u8,
    /// How long the network holds the addresses it gives out.
    pub lease_seconds: i64,
    /// Whether the network accepts the name a client asks to be
    /// called, which decides whether an acknowledgement echoes it
    /// back in option 12.
    ///
    /// Absent means off, which is teneral's default and not the
    /// reference implementation's: a case captured against a server
    /// that was taking client names says so here, and one captured
    /// against `--dhcp-ignore-names` or whose exchange carries no
    /// name leaves it out. It is part of the configuration in exactly
    /// the sense the ranges are -- a reply is not a function of the
    /// request alone.
    #[serde(default)]
    pub accept_client_names: bool,
    /// The spans it may give addresses out of.
    ///
    /// `default` because a network that answers no DHCP needs none: a
    /// DNS case's configuration is the zones and the records, and a
    /// pool it never gives an address out of would be a fact about
    /// the capture that the capture does not record.
    #[serde(default)]
    pub ranges: Vec<Range>,
    /// The suffixes it is authoritative for, each with the lifetime
    /// its records are published at.
    ///
    /// Part of the configuration in exactly the sense the ranges are,
    /// and for the same reason: an answer is not a function of the
    /// query alone. Which names a server holds, and how long a
    /// resolver may keep them, is the network's.
    #[serde(default)]
    pub zones: Vec<Zone>,
    /// The records an operator wrote into those zones.
    #[serde(default)]
    pub records: Vec<Record>,
    /// The DHCPv4 option values it configures, by code.
    ///
    /// Part of the configuration in exactly the sense the ranges are.
    /// A configured value replaces what the front-end derives from the
    /// arrival interface for the two codes it derives, and is the only
    /// source there is for the other five, so a case captured against
    /// a server that was given one has to say so or the comparison
    /// would be against a configuration the capture was not taken
    /// under.
    ///
    /// The order of this list is not load-bearing and is deliberately
    /// not asserted on: the store holds these keyed by network and
    /// code, so there is no configuration order for either
    /// implementation to reproduce. Which is itself the reason a case
    /// carrying several of them records the option order as a
    /// divergence.
    #[serde(default)]
    pub dhcp_options: Vec<DhcpOptionValue>,
    /// The resolvers it forwards to, which is what makes forwarding
    /// opt-in per network rather than a global switch.
    ///
    /// Recorded even where no case forwards, because it changes an
    /// answer this rig does compare: a capture taken against a server
    /// configured with an upstream is a capture of a server offering
    /// recursion, and `ra` is in the flags word.
    #[serde(default)]
    pub resolvers: Vec<Ipv4Addr>,
    /// The leases the server already held when the exchange was
    /// captured.
    ///
    /// Part of the configuration in the same sense as the ranges: a
    /// renewal, a release and a refusal are all answers to a client
    /// the server has a record of, so a case for one of them that
    /// started from an empty store would be asking a different
    /// question. Each lease here was granted by an earlier exchange in
    /// the same capture, which is what makes it a record of what was
    /// there rather than a convenient fiction.
    #[serde(default)]
    pub leases: Vec<Held>,
}

/// One span of addresses a network may give out.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub name: String,
    pub first: Ipv4Addr,
    pub last: Ipv4Addr,
}

/// One zone a network publishes.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Zone {
    /// The suffix, without a trailing dot. The same suffix in another
    /// network is a different zone and is the ordinary case here.
    pub suffix: String,
    /// How long a resolver may cache a record this zone publishes.
    /// Zero is a lifetime and not an unset value.
    pub ttl_seconds: i64,
}

/// One record an operator wrote.
///
/// The type is the key that is set rather than a `type` field beside
/// the data, which is the same reasoning the store's `RecordData` is
/// an enum for: a type and a payload that disagree are unrepresentable
/// instead of refused, so a case cannot say `type = "a"` beside a
/// domain name. Exactly one of the three is set, and a case setting
/// none or two is refused with a sentence rather than defaulted.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The whole owner name, not a label relative to a zone.
    pub name: String,
    /// An address record's address.
    #[serde(default)]
    pub address: Option<Ipv4Addr>,
    /// An alias's target, as a domain name.
    #[serde(default)]
    pub cname: Option<String>,
    /// A text record's character-strings, in order. A list of one is
    /// written as a list of one: `txt = ["hello"]`, so that a case
    /// cannot be read as holding one string where it holds two.
    #[serde(default)]
    pub txt: Option<Vec<String>>,
}

impl Record {
    /// What this record says, as the store holds it.
    pub fn data(&self) -> Result<RecordData, String> {
        match (&self.address, &self.cname, &self.txt) {
            (Some(address), None, None) => Ok(RecordData::A(*address)),
            (None, Some(target), None) => Ok(RecordData::Cname(target.clone())),
            (None, None, Some(strings)) => Ok(RecordData::Txt(strings.clone())),
            (None, None, None) => Err(format!(
                "the record {} says nothing: one of address, cname or txt is the record's data",
                self.name
            )),
            _ => Err(format!(
                "the record {} sets more than one of address, cname and txt, so it names more \
                 than one record",
                self.name
            )),
        }
    }
}

/// One DHCPv4 option value an operator configured.
///
/// The code as a number, which is what an operator writes and what the
/// store's column holds, and the value in the store's own canonical
/// spelling -- so a case says what was configured in the words the
/// configuration is kept in rather than in a rendering of it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DhcpOptionValue {
    pub code: u8,
    pub value: String,
}

/// One lease the server held when the exchange was captured.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Held {
    pub address: Ipv4Addr,
    /// The client holding it, by the hardware address an operator
    /// would type.
    pub mac: String,
    /// The name that client asked to be called, where the capture
    /// recorded it asking.
    ///
    /// Absent is a lease with no name, which is what a DHCP case's
    /// leases are: the exchange being compared sends its own name
    /// again, so a name here would be a fact the capture does not
    /// record. A DNS case's leases are the other way round -- the
    /// name is the whole of why the lease is in the configuration --
    /// and the order of this list is the order the names were
    /// claimed, which is what decides a collision.
    #[serde(default)]
    pub hostname: Option<String>,
}

/// Where the bytes came from. Every field here is provenance rather
/// than something the comparison needs, and the harness prints the
/// lot on every run: a corpus whose origin is recorded only in a
/// commit message is a corpus nobody can re-derive.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    /// The date the exchange was observed, `YYYY-MM-DD`.
    pub observed: String,
    /// The program that sent the reply, and what it was running on.
    pub server: String,
    /// The program that sent the request, likewise.
    pub client: String,
    /// The link layer the fixtures are frames of, as libpcap names it.
    pub link_type: String,
    /// The capture file the frames were taken from, and its digest.
    /// The file itself is deliberately not in this repository.
    pub pcap: String,
    pub pcap_sha256: String,
    /// Which frames of that capture these fixtures are.
    pub frames: String,
    /// The experiment write-up that holds the run and its output.
    pub write_up: String,
    /// How many bytes each fixture decodes to. Recorded so that an
    /// accidental edit to a fixture fails here rather than changing
    /// what the corpus claims was observed.
    pub request_bytes: usize,
    /// Absent exactly where `response` is.
    #[serde(default)]
    pub response_bytes: Option<usize>,
}

/// What the comparison asserts, and whether it can run yet.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Comparison {
    pub status: Status,
    /// Whether teneral answers this exchange at all.
    ///
    /// `answer` is the ordinary case. `silence` says teneral
    /// deliberately says nothing -- either because the capture holds
    /// no reply either, or because this is a request the reference
    /// implementation serves and this front-end refuses.
    #[serde(default)]
    pub expect: Expect,
    /// The fields of the reply that must match the capture, by name.
    pub fields: Vec<String>,
    /// The agreements within one reply that must hold, in the capture
    /// and in teneral's answer alike.
    ///
    /// For the things that cannot be compared with the capture because
    /// teneral legitimately chooses otherwise: which address comes out
    /// of a pool is its own choice, so `yiaddr` is asserted to agree
    /// with the address the reply was sent to rather than to be the
    /// address dnsmasq picked.
    #[serde(default)]
    pub agree: Vec<String>,
    /// The fields that must *differ*, because teneral differs on
    /// purpose.
    ///
    /// Asserted rather than left out: a divergence nobody wrote down
    /// is indistinguishable, a year later, from a case nobody wrote,
    /// and a divergence that quietly stops being one should fail here
    /// so that somebody decides whether the case or the code moved.
    #[serde(default)]
    pub diverges: Vec<String>,
    /// What the comparison asserts, in prose. The field lists above
    /// say what is checked; this says why, and what deliberately is
    /// not checked at all.
    pub asserts: String,
}

/// Whether teneral answers an exchange.
#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Expect {
    /// teneral puts a reply on the wire, and it is compared.
    #[default]
    Answer,
    /// teneral puts nothing on the wire, which is the whole
    /// assertion.
    Silence,
}

/// Whether a case's comparison runs.
#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Nothing in this repository can answer this exchange yet. The
    /// harness says so on every run rather than reporting a pass.
    Pending,
    /// A subject is registered and the comparison runs.
    Compared,
}

/// A directory in the corpus, loaded or not.
///
/// A directory that cannot be loaded is still an entry, because the
/// alternative is skipping it: a case whose metadata does not parse
/// would then be a case that checks nothing and says nothing.
pub struct Entry {
    pub name: String,
    pub dir: PathBuf,
    pub case: Result<Case, String>,
}

/// Every directory in the corpus, in name order.
pub fn load() -> Result<Vec<Entry>, String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/differential/corpus");
    let listing =
        std::fs::read_dir(&dir).map_err(|why| format!("cannot read {}: {why}", dir.display()))?;

    let mut directories = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|why| format!("cannot read {}: {why}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            directories.push(path);
        }
    }
    directories.sort();

    Ok(directories.into_iter().map(read_case).collect())
}

/// One case directory.
fn read_case(dir: PathBuf) -> Entry {
    let name = match dir.file_name().and_then(|name| name.to_str()) {
        Some(name) => name.to_owned(),
        // A path that came from read_dir has a final component, and
        // one that is not valid UTF-8 is a case nobody can name in a
        // provenance citation anyway.
        None => dir.display().to_string(),
    };
    let case = parse(&dir.join(METADATA));
    Entry { name, dir, case }
}

fn parse(path: &Path) -> Result<Case, String> {
    let text = std::fs::read_to_string(path).map_err(|why| {
        format!(
            "cannot read {}: {why}. Every directory in the corpus is a case and needs one: a \
             directory of bytes with no metadata names no provenance row, so there is nothing \
             to say what the bytes are evidence of.",
            path.display()
        )
    })?;
    toml::from_str(&text).map_err(|why| format!("{}: {why}", path.display()))
}
