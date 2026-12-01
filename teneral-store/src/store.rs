//! The interface the store is reached through.
//!
//! Two traits, because a store and a consistent view of one are
//! different things with different lifetimes: [`BindingStore`] is the
//! store, and [`ReadHandle`] is a view of it frozen at a position in
//! its history.
//!
//! Everything about their shape comes from the five demands the API
//! specification makes of the storage layer, in
//! `docs/api-design.md`. They are restated here against the methods
//! that serve them, so that a second implementation can tell a shape
//! that was chosen from one that merely happened:
//!
//! 1. **A total order over mutations, assigned by the store.** Every
//!    mutating method on [`BindingStore`] returns the [`Cursor`] it
//!    was assigned. A write that returned nothing would leave the
//!    layer above to invent an order, and with more than one writer
//!    there is no consistent order to invent.
//! 2. **Reads consistent with a point in that order.**
//!    [`BindingStore::read`] hands back a [`ReadHandle`], which
//!    reports the cursor it reads at and answers every question from
//!    that one position for as long as it is held.
//! 3. **Compare-and-set on identity.** The methods that change or
//!    remove an existing resource take the cursor the caller read it
//!    at and refuse if the resource has moved on. A read followed by
//!    a write would be correct only until something got in between.
//!    The two the specification names by hand are both here and both
//!    are one method: [`BindingStore::create_binding`] refuses an
//!    address a lease holds, and
//!    [`BindingStore::create_binding_revoking_lease`] takes the lease
//!    and writes the binding in one transaction. Note that two of
//!    these methods compare an identity rather than a position --
//!    [`BindingStore::renew_lease`] compares the client, and
//!    [`BindingStore::create_binding_revoking_lease`] compares the
//!    lease id -- because those are the tokens their callers have.
//!    Each says so where it is declared.
//! 4. **The network is a parameter of every method**, not a column
//!    an implementation is trusted to filter on. The exceptions are
//!    enumerated in each trait's doc comment below, because a reader
//!    needs to be able to tell a deliberate one from an oversight.
//! 5. **History retention belongs to the store.** The event every
//!    write emits is durable, written in the same transaction as the
//!    write it describes -- and so is the truncation that keeps the
//!    history finite: the bound is applied inside the write that
//!    triggered it, and the low-water mark it moves is a row in the
//!    database rather than a counter in memory.
//!    [`ReadHandle::history`] is where that history is read, and a
//!    position that has fallen outside the window is told so rather
//!    than handed an empty answer, which is the whole reason the mark
//!    is kept. A ring buffer in the layer above would lose its history
//!    at every restart and so turn every restart into a resync for
//!    every consumer, which is the resume path wasted entirely.

use async_trait::async_trait;
use tokio::sync::watch;

use crate::actor::Actor;
use crate::cursor::Cursor;
use crate::error::Result;
use crate::history::{Digest, History, Snapshot};
use crate::identity::{Epoch, StoreIdentity};
use crate::model::{
    AddressRange, Attachment, Binding, DhcpOption, DhcpOptionCode, Explanation, ForwardName, Lease,
    NameAnswer, Network, RecordData, StaticRecord, UpstreamResolver, Zone,
};
use crate::selector::{ClientIdentity, Selector};

/// The binding store: everything that changes it, and the two reads
/// that cannot be answered from inside one network.
///
/// Mutating methods return the cursor their write was assigned. That
/// is not a convenience. Each write also appends an event describing
/// its result, in the same transaction, so a write that could not
/// name its cursor would be a write that had emitted no event -- and
/// a store whose history silently misses a change is worse than one
/// that refused the change outright.
///
/// **Every mutating method takes the actor that is making the write**,
/// and the store stamps it on the event and on the row in the same
/// statements that write them. `docs/api-design.md` asks that every
/// write record who made it, and the log alone cannot answer that
/// question for long: the retained history is bounded, so the event
/// naming who last moved a binding is evicted while the binding
/// itself stays. Both are therefore kept, and the two answer
/// different questions -- the log says who made a write that has
/// since been superseded, and the row says who made the write that
/// produced the state something is answering with now.
///
/// The actor is a parameter rather than something a store is
/// configured with, because one store serves every connection: an
/// actor held on the store would be whichever request set it last.
/// [`BindingStore::mint_epoch`] appends no event and writes no
/// resource row, so it stamps the identity row instead, and
/// [`BindingStore::identity`] is what reads that back -- a column
/// nothing selects answers nothing.
///
/// Reads that name a network are on [`ReadHandle`] rather than here,
/// so that the ordinary way to read several things is to read them
/// all at one position. The two reads that remain here answer
/// questions that have no network to be scoped by, and both are in
/// the enumerated list below.
///
/// Implementations are `Send + Sync` and every method takes `&self`:
/// a store is shared, and the serialisation of writes is the
/// implementation's business rather than something a caller arranges
/// with a lock it remembered to take.
///
/// Store-global methods, enumerated so that a reader can tell them
/// from an oversight: `epoch`, `schema_version`, `read`,
/// `interface_owner`, `cross_network_answers`, `live_views`,
/// `subscribe`, `identity`, `mint_epoch`.
///
/// - `epoch` and `schema_version` describe the file. An epoch per
///   network would qualify nothing, because the sequence numbers it
///   qualifies are one order over every network together; a schema
///   belongs to a database and not to a network inside it.
/// - `read` opens a view at a position in that same cross-network
///   order, so it is scoped by a cursor rather than by a network.
/// - `interface_owner` is the one method whose answer *is* a network,
///   which is why it cannot take one. It is the resolution step the
///   datapath performs before anything is scoped: a packet arrives on
///   an interface, and this is what turns that into the network whose
///   configuration may be consulted. Note how it differs from the
///   shape demand 4 warns against -- a method that takes an address
///   and lets the implementation scope by network. This one takes no
///   network and returns the one it found, so a caller cannot ask it
///   about a network and be given another's answer.
/// - `cross_network_answers` counts the answers this store refused
///   for naming the wrong network. The quantity belongs to the store
///   rather than to a network in it, because each reading *is* a
///   disagreement between two networks and attributing it to one of
///   them would hide which pair it was. The error names both, which
///   is where that detail belongs.
/// - `live_views` counts the views held of the whole store. A view is
///   scoped by a position rather than by a network, so the count of
///   them cannot be attributed to one either.
/// - `subscribe` reports where the one order has reached, and that
///   order spans every network. A per-network signal would be a
///   signal about a cursor whose other half is not per-network.
/// - `mint_epoch` replaces the half of every cursor that qualifies
///   every network's positions at once, so there is no network whose
///   epoch it could be asked to replace, and `identity` reads back
///   what that mint recorded.
#[async_trait]
pub trait BindingStore: Send + Sync {
    /// The epoch a consumer's remembered position has to match for
    /// the store to be able to continue it.
    ///
    /// Serves demand 1: it is the half of every cursor that is not a
    /// sequence number.
    ///
    /// A value rather than a borrow, because
    /// [`BindingStore::mint_epoch`] replaces it. A borrow would be a
    /// borrow of state another caller can change, and an
    /// implementation keeping it behind a lock could not hand one out
    /// at all. What this answers with is the epoch as it stood when
    /// it was asked, which is the whole of what a comparison needs.
    fn epoch(&self) -> Epoch;

    /// What the store says about itself: the epoch it issues
    /// positions in, and who replaced that epoch when.
    ///
    /// Not part of any demand, and the companion to
    /// [`BindingStore::mint_epoch`]. A consumer told that the epoch
    /// changed knows only that it has to start again; an operator
    /// asking why wants the other two values, and wants them from the
    /// database rather than from a log that may have rotated away.
    ///
    /// It reads the file rather than reporting what this process
    /// remembers, so a store whose epoch another process minted
    /// answers with the mint rather than with its own open.
    async fn identity(&self) -> Result<StoreIdentity>;

    /// The schema version of the database behind this store.
    ///
    /// Not part of any demand. It is here because an operator
    /// diagnosing a refusal to open, or a consumer deciding whether a
    /// feature exists, has no other way to ask.
    fn schema_version(&self) -> u32;

    /// How many answers this store has refused because the row it
    /// read belonged to a network other than the one asked about.
    ///
    /// Not part of any demand, and the most useful number the store
    /// exports. In a correct store it is zero for the life of the
    /// process, which makes a single non-zero reading unambiguous and
    /// in need of no baseline to interpret -- a better alarm than any
    /// rate. It is a count of answers *refused*, not of wrong answers
    /// served: the store returns an error and increments this rather
    /// than handing over a row from the wrong network, because a
    /// mechanism that noticed a cross-network leak and served it
    /// anyway would have converted a bug into a metric.
    fn cross_network_answers(&self) -> u64;

    /// How many views of this store are held right now.
    ///
    /// Not part of any demand. It is on the trait rather than on an
    /// implementation because the thing it is read for is a bound,
    /// and the bound belongs to the layer above: a server holding a
    /// `dyn BindingStore` has to be able to read the number it is
    /// bounding. Each view costs a thread for as long as it is held,
    /// which is what makes the number worth asking for, and it
    /// returns to zero when every consumer has let go.
    ///
    /// It counts every view this store has handed out, whatever
    /// opened it. A bound enforced on one layer's own count and
    /// reported against this one is the arrangement that notices the
    /// day the two disagree.
    fn live_views(&self) -> usize;

    /// A receiver that moves whenever the store's order advances.
    ///
    /// Serves demand 1 from the other side: the store assigns the
    /// order, so the store is the only thing that can say when it
    /// moved. Without this a consumer could only poll the history,
    /// and a view is a thread -- polling would cost a thread per poll
    /// per consumer, which makes this a matter of correctness and
    /// cost rather than of convenience.
    ///
    /// It carries the latest position and not the events. A receiver
    /// that missed three movements sees only the newest, and that is
    /// wanted rather than tolerated: this is a signal to go and read,
    /// and what to read is answered by the history after the position
    /// the reader itself last reached.
    ///
    /// **The position it reports has already been committed.** A
    /// notification that outran its own transaction would send every
    /// reader to a position nothing can see yet, and the symptom
    /// would be an intermittently empty read rather than an error.
    fn subscribe(&self) -> watch::Receiver<Cursor>;

    /// Open a view of the store at a single position in its order.
    ///
    /// Serves demand 2. The handle may be held across the caller's
    /// awaits and answers every question from the position it reports
    /// until it is dropped, so a consumer can read a snapshot of
    /// several resources and then resume a stream at exactly the
    /// cursor the snapshot was taken at, with no gap and no overlap.
    ///
    /// A handle costs the store a thread for its lifetime, so it is
    /// something to open, use and drop rather than to keep by.
    async fn read(&self) -> Result<Box<dyn ReadHandle>>;

    /// Which network, if any, has claimed the interface `ifname` in
    /// the namespace `namespace`.
    ///
    /// Store-global, for the reason in this trait's doc comment: the
    /// answer is a network, so there is no network to ask within.
    /// `None` means no network has claimed it, which is a different
    /// thing from a network having claimed it and configured nothing.
    ///
    /// [`ReadHandle::interface_owner`] answers the same question and
    /// is not a duplicate of this one, so neither should be removed
    /// as one. This is the question the datapath asks for every
    /// packet it answers, which is why it is here: it needs an answer
    /// cheaply and with no position attached, and a view costs a
    /// thread for as long as it is held -- a thread per packet. The
    /// one on a view answers as of a position, alongside whatever
    /// else the caller is reading at it.
    async fn interface_owner(&self, namespace: &str, ifname: &str) -> Result<Option<Attachment>>;

    /// Create a network called `network`.
    ///
    /// Serves demands 1 and 3. The create is itself a compare-and-set
    /// against the resource not existing: a name already in use is
    /// refused rather than overwritten, and the refusal says which
    /// name.
    async fn create_network(&self, actor: &Actor, network: &str) -> Result<Cursor>;

    /// Set what `network` configures -- how long it holds the
    /// addresses it gives out, and whether it accepts the name a
    /// client asks to be called -- when it is still at `expected`.
    ///
    /// Serves demands 1, 3 and 4. It is the whole of what a network
    /// configures beyond its name and its children, and the reason
    /// there is anything at all is that a duration cannot be observed.
    /// A front-end derives the rest of what its answer carries from
    /// the interface a request arrived on, reading it afresh each
    /// time; how long a client keeps an address is a decision somebody
    /// made, so it lives here, where everything else this store
    /// answers from lives.
    ///
    /// The compare-and-set is on the network's own position rather
    /// than on nothing, and the difference shows when two callers
    /// compute a new value from one they read: the second would write
    /// over the first with nothing saying so, and what it would cost
    /// is every client that renewed in between being told the wrong
    /// number for as long as it holds its address.
    ///
    /// A network nobody has configured answers with the schema's
    /// defaults, so there is no unset state for a caller to handle and
    /// no create-then-configure pair for one to get half-way through.
    ///
    /// Both values in one call, because together they are the whole of
    /// what a network configures and an event carries a resource's
    /// whole post-state: an operation per value would be an operation
    /// per value a consumer has to apply in the right order to arrive
    /// at the state the store is in.
    ///
    /// `accept_client_names` is off by default, which is the safe end
    /// of a switch whose other end accepts a write into a network's
    /// name space from whoever is on the link. Where it is off, a
    /// client's name is not stored on its lease, and a name stored
    /// while it was on is not answered with.
    async fn update_network(
        &self,
        actor: &Actor,
        network: &str,
        expected: &Cursor,
        lease_seconds: i64,
        accept_client_names: bool,
    ) -> Result<Cursor>;

    /// Remove the network `network`, which must still be at `expected`.
    ///
    /// Serves demands 1, 3 and 4. A network that still has interfaces
    /// attached or ranges configured is refused rather than emptied,
    /// and the refusal names what is in the way: deleting a network
    /// and silently detaching its interfaces would hand those
    /// interfaces to whichever network claimed them next.
    async fn delete_network(
        &self,
        actor: &Actor,
        network: &str,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Claim the interface `ifname` in `namespace` for `network`.
    ///
    /// Serves demands 1, 3 and 4, and it is the most important
    /// refusal in the store. An interface belongs to exactly one
    /// network; a claim on one another network already holds is
    /// refused by the database itself, and the refusal names the
    /// network holding it. That refusal is where a cross-network leak
    /// would otherwise be *configured* rather than coded, and it is
    /// what lets the datapath treat a packet's arrival interface as a
    /// complete answer to which network the packet belongs to.
    async fn attach_interface(
        &self,
        actor: &Actor,
        network: &str,
        namespace: &str,
        ifname: &str,
    ) -> Result<Cursor>;

    /// Release `network`'s claim on `ifname` in `namespace`, which
    /// must still be at `expected`.
    ///
    /// Serves demands 1, 3 and 4. An interface another network holds
    /// is not found rather than detached, because the caller asked
    /// within its own network and is entitled to an answer about its
    /// own network only.
    async fn detach_interface(
        &self,
        actor: &Actor,
        network: &str,
        namespace: &str,
        ifname: &str,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Give `network` a range called `name` running from `first` to
    /// `last` inclusive.
    ///
    /// Serves demands 1, 3 and 4. Refused if the network already has
    /// a range of that name, or if the span would overlap one of that
    /// network's existing ranges -- two ranges in one network that
    /// both contain an address make "the lowest free address" a
    /// question with two answers. An identical span in a *different*
    /// network is not a conflict and is not refused; two networks
    /// using the same addresses is the case this store exists to get
    /// right.
    async fn create_address_range(
        &self,
        actor: &Actor,
        network: &str,
        name: &str,
        first: std::net::Ipv4Addr,
        last: std::net::Ipv4Addr,
    ) -> Result<Cursor>;

    /// Move the ends of `network`'s range `name`, which must still be
    /// at `expected`.
    ///
    /// Serves demands 1, 3 and 4. The compare-and-set is what makes
    /// this safe to offer at all: an operator resizing a pool read it
    /// first, and a resize computed from a stale read can move the
    /// pool over addresses something else was told it owned.
    async fn update_address_range(
        &self,
        actor: &Actor,
        network: &str,
        name: &str,
        expected: &Cursor,
        first: std::net::Ipv4Addr,
        last: std::net::Ipv4Addr,
    ) -> Result<Cursor>;

    /// Remove `network`'s range `name`, which must still be at
    /// `expected`.
    ///
    /// Serves demands 1, 3 and 4.
    async fn delete_address_range(
        &self,
        actor: &Actor,
        network: &str,
        name: &str,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Configure `network`'s answer for the client identified by
    /// `selector`.
    ///
    /// Serves demands 1, 3 and 4. The create is a compare-and-set
    /// against the binding not existing: a selector this network
    /// already has a binding for is refused rather than overwritten,
    /// because two configured answers for one client is a question
    /// with two answers and the operator has to say which they meant.
    ///
    /// The same selector in another network is not a conflict and
    /// never was. A selector means nothing outside a network -- the
    /// same hardware address in two networks is two unrelated clients
    /// -- which is why it is a parameter beside the network here and
    /// not a resource with an identity of its own.
    async fn create_binding(
        &self,
        actor: &Actor,
        network: &str,
        selector: &Selector,
        address: std::net::Ipv4Addr,
        hostname: Option<&str>,
    ) -> Result<Cursor>;

    /// Change what `network` answers the client identified by
    /// `selector`, which must still be at `expected`.
    ///
    /// Serves demands 1, 3 and 4. The selector itself cannot be
    /// changed: it is the binding's identity, so a binding whose
    /// selector moved is a different binding, and a consumer watching
    /// the history has to be told that one resource went away and
    /// another arrived rather than that one changed shape.
    async fn update_binding(
        &self,
        actor: &Actor,
        network: &str,
        selector: &Selector,
        expected: &Cursor,
        address: std::net::Ipv4Addr,
        hostname: Option<&str>,
    ) -> Result<Cursor>;

    /// Remove `network`'s binding for `selector`, which must still be
    /// at `expected`.
    ///
    /// Serves demands 1, 3 and 4.
    async fn delete_binding(
        &self,
        actor: &Actor,
        network: &str,
        selector: &Selector,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Configure `network`'s answer for `selector`, taking the lease
    /// that holds `address` away from its holder in the same
    /// operation.
    ///
    /// Serves demands 1, 3 and 4, and it is the second of the two
    /// operations the specification names as single ones. It is one
    /// operation because both writes are in one transaction: a
    /// refused binding rolls the revocation back with it, so there is
    /// no state in which an address was taken from a client and the
    /// binding that justified taking it was not written.
    ///
    /// `holder` is the lease id, which is the identity
    /// [`BindingStore::create_binding`]'s refusal named. The lease id
    /// changes when and only when the address changes holder, so a
    /// renewal in between does not invalidate the instruction and a
    /// reassignment does -- which is the distinction an operator
    /// taking an address from a named client cares about, and the
    /// reason the token is the id rather than the position of the
    /// lease's last write.
    async fn create_binding_revoking_lease(
        &self,
        actor: &Actor,
        network: &str,
        selector: &Selector,
        address: std::net::Ipv4Addr,
        hostname: Option<&str>,
        holder: &Cursor,
    ) -> Result<Cursor>;

    /// Record a client presenting `identity` as holding `address` in
    /// `network` for `duration` seconds.
    ///
    /// Serves demands 1, 3 and 4. This is the path for an address
    /// something else chose -- a reservation an operator configured,
    /// or an address a consumer allocates elsewhere and wants the
    /// store to agree with -- so the address does not have to fall
    /// inside any of the network's ranges. A network with no range at
    /// all is an ordinary configuration here, and a reservation
    /// outside a pool is how an operator holds an address the pool
    /// can never hand out.
    ///
    /// The compare-and-set is on the holder. An address this client
    /// already holds is renewed and keeps its lease id; one whose
    /// lease has lapsed is taken afresh with a new id, the holding
    /// that ended not being the one that begins; one another client
    /// holds is refused, naming the holder, because moving an address
    /// between clients is something a caller has to ask for.
    ///
    /// Returns the position the write was assigned and the lease as
    /// it now stands. The lease carries that same position, and both
    /// are returned because each answers a different question: the
    /// position orders the write against a stream the caller may be
    /// watching, and the lease says which identity and which lease id
    /// the address was recorded under without a second read at a
    /// later position.
    ///
    /// `hostname` is the name the client asked to be called. It is
    /// stored where `network` accepts client names and dropped where
    /// it does not -- dropped rather than refused, because the switch
    /// is a network's policy and a caller that read it a moment
    /// earlier should not lose a client its address to an operator
    /// changing it in between. The lease returned says what was
    /// stored. A value that is not a one-label name at all *is*
    /// refused, naming what was wrong with it: a front-end drops such
    /// a name before it gets here, which is what keeps this error path
    /// out of a stranger's reach.
    ///
    /// Storing a name is not the same as answering with it. Which name
    /// a network publishes is decided when a name is read
    /// ([`ReadHandle::client_name_holder`]), so a name an operator's
    /// record or another client's lease already holds is recorded here
    /// and simply not published.
    async fn acquire_lease(
        &self,
        actor: &Actor,
        network: &str,
        identity: &ClientIdentity,
        address: std::net::Ipv4Addr,
        duration: i64,
        hostname: Option<&str>,
    ) -> Result<(Cursor, Lease)>;

    /// Give a client presenting `identity` an address this store
    /// chooses in `network`, for `duration` seconds.
    ///
    /// Serves demands 1, 3 and 4. The order the candidates are
    /// considered in is specified -- the address the client already
    /// holds, then the one it held until its lease lapsed, then the
    /// one it asked for, then one from the pool -- and the choice of
    /// the *lowest free* address within the pool is this project's,
    /// the specification saying nothing about which address a pool
    /// offers. [`crate::Lease`] and the store's own documentation
    /// carry the citation and the reasoning.
    ///
    /// `requested` is what the client asked for, if it asked. It is
    /// honoured only at its place in that order and only if the
    /// address is allocatable, so a client cannot talk its way past a
    /// lease or a reservation by asking.
    ///
    /// Returns the position and the lease, for the reason given on
    /// [`BindingStore::acquire_lease`], and `hostname` means what it
    /// means there.
    async fn allocate_lease(
        &self,
        actor: &Actor,
        network: &str,
        identity: &ClientIdentity,
        requested: Option<std::net::Ipv4Addr>,
        duration: i64,
        hostname: Option<&str>,
    ) -> Result<(Cursor, Lease)>;

    /// Extend the lease on `address` in `network` by `duration`
    /// seconds, keeping its lease id.
    ///
    /// Serves demands 1, 3 and 4, and its compare-and-set is on
    /// identity rather than on a position -- which is the form demand
    /// 3 asks for and the only one this caller can satisfy. A renewal
    /// arrives as a client's request on the wire, carrying what the
    /// client presents and no position in the store's order. So the
    /// refusals are the two an identity can decide: an address held
    /// by another client is refused and names it, and an address
    /// whose lease has lapsed is refused as having no live lease,
    /// because the address was free in the interim and may have been
    /// given away. A client in that position acquires again, and
    /// acquiring is what issues a new lease id.
    ///
    /// `hostname` means what it means on
    /// [`BindingStore::acquire_lease`], and a renewal carrying none
    /// clears the name the lease held: what a client asks to be called
    /// is a fact about the request in front of the server, so a client
    /// that stops sending a name stops having one.
    async fn renew_lease(
        &self,
        actor: &Actor,
        network: &str,
        address: std::net::Ipv4Addr,
        identity: &ClientIdentity,
        duration: i64,
        hostname: Option<&str>,
    ) -> Result<Cursor>;

    /// Take the lease on `address` in `network` away, which must
    /// still be at `expected`.
    ///
    /// Serves demands 1, 3 and 4. One method for two callers, because
    /// they are the same write: an operator taking an address back,
    /// and a front-end handling a client that has given one up. Both
    /// have the position, having read the lease in order to decide.
    ///
    /// A lapsed lease may be revoked. Nothing holds the address, but
    /// the row is still there, and removing it is how a caller says
    /// so deliberately rather than waiting for a sweep.
    async fn revoke_lease(
        &self,
        actor: &Actor,
        network: &str,
        address: std::net::Ipv4Addr,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Record the expiry of every lease in `network` whose instant has
    /// passed, and remove the rows.
    ///
    /// Serves demands 1, 4 and 5, and it is worth being plain about
    /// what it is *not*. Nothing in this store waits for it. Every
    /// read evaluates expiry itself and every allocation refuses an
    /// address a live lease holds, so a sweeper that never runs
    /// leaves the store's answers correct and only its history quiet
    /// -- which is the point: a sweeper that dies cannot cause a
    /// double allocation. Its one job is to turn expiries into events
    /// so that a consumer watching the history is told an address was
    /// given up rather than left to compare an instant against its
    /// own clock. Nothing written later should come to depend on this
    /// having run.
    ///
    /// Returns the position of the last event it wrote and the leases
    /// it removed. The position is `None` when nothing had expired: a
    /// sweep that removed nothing wrote nothing, and reporting a
    /// position for it would invent one.
    async fn sweep_expired_leases(
        &self,
        actor: &Actor,
        network: &str,
    ) -> Result<(Option<Cursor>, Vec<Lease>)>;

    /// Make `network` authoritative for `suffix`, publishing the
    /// records in it with a TTL of `ttl_seconds`.
    ///
    /// Serves demands 1, 3 and 4. The create is a compare-and-set
    /// against the zone not existing: a suffix this network already
    /// publishes is refused rather than overwritten, two configured
    /// answers for one suffix being a question the operator has to
    /// settle.
    ///
    /// The same suffix in another network is not a conflict and is the
    /// ordinary case. This is the second axis of the property the
    /// store exists to get right, and the newer one: two networks may
    /// share an address, and from here they may share a *name*. An
    /// answer from the wrong network's zone is worse than a wrong
    /// address, because an address that does not work is noticed in
    /// minutes while a name that resolves to somebody else's host is a
    /// working connection to the wrong machine.
    ///
    /// The suffix is stored in the lower-case form a lookup compares,
    /// and a suffix the DNS wire format could not carry is refused
    /// here rather than stored and discovered by whatever tried to
    /// answer from it.
    async fn create_zone(
        &self,
        actor: &Actor,
        network: &str,
        suffix: &str,
        ttl_seconds: i64,
    ) -> Result<Cursor>;

    /// Change how long `network`'s zone `suffix` publishes its records
    /// for, where the zone is still at `expected`.
    ///
    /// Serves demands 1, 3 and 4. The TTL is the only changeable thing
    /// a zone has: the suffix is its identity, so a zone whose suffix
    /// moved is a different zone and a consumer has to be told that
    /// one went away and another arrived.
    async fn update_zone(
        &self,
        actor: &Actor,
        network: &str,
        suffix: &str,
        expected: &Cursor,
        ttl_seconds: i64,
    ) -> Result<Cursor>;

    /// Remove `network`'s zone `suffix`, which must still be at
    /// `expected`.
    ///
    /// Serves demands 1, 3 and 4. A zone with records still inside it
    /// is refused rather than emptied, and the refusal names one of
    /// them, for the reason a network with interfaces attached is: a
    /// record whose zone has gone stays in the store, answers nothing,
    /// and says nothing about why.
    async fn delete_zone(
        &self,
        actor: &Actor,
        network: &str,
        suffix: &str,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Write `data` for `name` into whichever of `network`'s zones the
    /// name falls inside.
    ///
    /// Serves demands 1, 3 and 4. The create is a compare-and-set
    /// against the record not existing, and it is the only
    /// compare-and-set a static record has: every part of one is part
    /// of its identity, so there is nothing to change and no update
    /// operation to change it with.
    ///
    /// One name may hold several records and that is the case the
    /// identity was widened for -- two addresses for one name is how a
    /// service on two hosts is published -- so a second record for a
    /// name is a write and not a conflict. A name falling inside none
    /// of the network's zones *is* refused, because a record no query
    /// could reach is a configured answer that is silently never
    /// given.
    async fn create_static_record(
        &self,
        actor: &Actor,
        network: &str,
        name: &str,
        data: &RecordData,
    ) -> Result<Cursor>;

    /// Remove `network`'s record of `data` for `name`, which must
    /// still be at `expected`.
    ///
    /// Serves demands 1, 3 and 4. The whole identity is named because
    /// the whole identity is what a record is: removing "the record
    /// for this name" would be removing several, and which several
    /// would depend on what else had been configured since the caller
    /// read it.
    async fn delete_static_record(
        &self,
        actor: &Actor,
        network: &str,
        name: &str,
        data: &RecordData,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Have `network` forward the queries it is not authoritative for
    /// to the resolver at `address`.
    ///
    /// Serves demands 1, 3 and 4. Forwarding is per network and is
    /// opt-in by configuring this: a network with none of these
    /// forwards nowhere, which is both the safe default and exactly
    /// what an authoritative-only deployment wants. There is no switch
    /// beside the collection, because the collection already says it
    /// and a flag would be a second place for one fact to be wrong.
    ///
    /// An address this network already forwards to is refused rather
    /// than written twice.
    async fn create_upstream_resolver(
        &self,
        actor: &Actor,
        network: &str,
        address: std::net::Ipv4Addr,
    ) -> Result<Cursor>;

    /// Stop `network` forwarding to `address`, which must still be at
    /// `expected`.
    ///
    /// Serves demands 1, 3 and 4. No update, for the reason a static
    /// record has none: the whole of this resource is its identity.
    /// Removing the last one is how a network stops forwarding at all,
    /// and that is not a special case of anything.
    async fn delete_upstream_resolver(
        &self,
        actor: &Actor,
        network: &str,
        address: std::net::Ipv4Addr,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Say what `network` answers for the DHCP option `code`, `value`
    /// being the text an operator wrote.
    ///
    /// Serves demands 1, 3 and 4. One method for configuring a code
    /// and for changing it, because the resource has one changeable
    /// part: `expected` is what says which the caller meant.
    /// `None` is a compare-and-set against the code not being
    /// configured -- a value already there is a conflict, naming it,
    /// rather than an overwrite -- and `Some` is a compare-and-set
    /// against the value still being at that position, exactly as a
    /// zone's TTL is. Neither is an unconditional write, which is the
    /// rule every other change in this trait keeps.
    ///
    /// The value arrives as text and is parsed here, according to its
    /// code, because the refusal is the interesting part and it
    /// belongs where every other refusal about a stored value is: a
    /// malformed address list, a search name no zone could hold, a
    /// route whose prefix is not a prefix, and a value too long for
    /// the one octet the format gives its length. The store keeps the
    /// one canonical rendering of what it accepted, so a value cannot
    /// have two spellings, and refuses rather than splitting a long
    /// one across several instances of the code.
    ///
    /// A code with no row is answered as the front-end derives it,
    /// which for the router and the resolver is the arrival
    /// interface's own address and for every other code is not at all.
    /// Which codes exist is [`DhcpOptionCode`]'s list, so a code
    /// nothing can encode cannot be named here.
    async fn set_dhcp_option(
        &self,
        actor: &Actor,
        network: &str,
        code: DhcpOptionCode,
        value: &str,
        expected: Option<&Cursor>,
    ) -> Result<Cursor>;

    /// Stop `network` answering for `code`, which must still be at
    /// `expected`.
    ///
    /// Serves demands 1, 3 and 4. The code goes back to whatever the
    /// front-end derives, and the absence of a row is that
    /// configuration rather than a special case of anything -- as the
    /// absence of an upstream resolver is the configuration that does
    /// not forward.
    async fn delete_dhcp_option(
        &self,
        actor: &Actor,
        network: &str,
        code: DhcpOptionCode,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Have `network` send `name`, and every name beneath it, to the
    /// resolver at `address` instead of answering it.
    ///
    /// Serves demands 1, 3 and 4. This is the one piece of
    /// configuration in this trait that lets a name inside a
    /// network's own zone leave the box, so it is worth saying
    /// exactly what it is: an *exception* to a zone's authority, for
    /// a name an operator names, and nothing else. Every other name
    /// in the zone is still answered out of the zone, and a miss is
    /// still an authoritative denial that is never forwarded.
    ///
    /// The name takes a record's grammar rather than a host name's,
    /// an underscore being a name's business and the shape this
    /// exists for. Two names are refused: one inside none of the
    /// network's zones, because which resolver such a name goes to is
    /// [`BindingStore::create_upstream_resolver`]'s question rather
    /// than this one; and one that *is* a zone's suffix, because a
    /// row covering a zone entire would leave every record in it
    /// unanswered with nothing saying so.
    ///
    /// The same name sent to a second resolver is a second row rather
    /// than a conflict -- the key is the network, the name and the
    /// address together -- and the same pair twice is refused.
    async fn create_forward_name(
        &self,
        actor: &Actor,
        network: &str,
        name: &str,
        address: std::net::Ipv4Addr,
    ) -> Result<Cursor>;

    /// Stop `network` sending `name` to `address`, which must still
    /// be at `expected`.
    ///
    /// Serves demands 1, 3 and 4. No update, for the reason a
    /// resolver has none: the whole of this resource is its identity.
    /// Removing the last row of a name gives the name back to the
    /// zone that publishes it, and that is not a special case of
    /// anything.
    async fn delete_forward_name(
        &self,
        actor: &Actor,
        network: &str,
        name: &str,
        address: std::net::Ipv4Addr,
        expected: &Cursor,
    ) -> Result<Cursor>;

    /// Give this store a new epoch, and say where the new order
    /// starts.
    ///
    /// Serves demand 1, and it is the operator's remedy for a store
    /// restored from a file-level backup. Such a restore brings the
    /// old epoch back together with a sequence counter wound back to
    /// the backup, so every position a consumer remembers is one this
    /// store may issue again -- different events under numbers a
    /// consumer has already seen, which is the failure the epoch is
    /// named for and the one case it cannot catch by itself. Minting
    /// makes the restored store honestly a different store: every
    /// cursor from the old order stops matching, so every consumer is
    /// told the epoch changed and reconverges from a snapshot.
    /// Minting *is* "everybody resync", expressed as data rather than
    /// as an instruction nobody can enforce.
    ///
    /// **The sequence counter does not restart.** What comes back is
    /// the position this store has reached, now in the new epoch, and
    /// the numbers carry on from there: a position from the old order
    /// is never issued again in the new one, so the two cannot be
    /// confused even by something that compared sequences and ignored
    /// epochs.
    ///
    /// The actor and the instant are recorded on the identity row,
    /// which is the one place a mint can be attributed: it appends no
    /// event, and the history that would have carried one is bounded
    /// anyway, while this answer has to outlive every consumer that
    /// resynced because of it. It is the most consequential write an
    /// operator can make -- every consumer holding a position is told
    /// to start again -- and [`BindingStore::identity`] is what asks
    /// the question back.
    async fn mint_epoch(&self, actor: &Actor) -> Result<Cursor>;
}

/// A view of the store frozen at one position in its order.
///
/// This is demand 2, and it is a handle rather than a set of getters
/// deliberately. Several independent reads of a changing store agree
/// most of the time, which is the worst possible property: a consumer
/// that assembled a snapshot from them would see a network's ranges
/// as they were before a change and its attachments as they were
/// after, and nothing in the result would say so. Every question put
/// to one handle is answered from the position it reports.
///
/// Dropping the handle ends the view. A handle costs the store a
/// thread while it lives, which is the price of being able to hold a
/// consistent view across a caller's awaits at all, and the reason it
/// is not something to keep open between requests.
///
/// Store-global methods, enumerated so that a reader can tell them
/// from an oversight: `cursor`, `networks`, `interface_owner`,
/// `explain`, `history_everywhere`.
///
/// - `cursor` is the position this view reads at, which spans every
///   network because the order does.
/// - `networks` lists the networks themselves. Its answer *is* the
///   set of networks, so there is no network it could be scoped by;
///   every other read here names one.
/// - `interface_owner` answers which network has claimed an
///   interface, so its answer is a network and there is none to ask
///   it within. It is the same question
///   [`BindingStore::interface_owner`] answers and not the same
///   method, for the reason both doc comments give: one is asked per
///   packet and must cost no view, and this one is asked as of a
///   position, beside a caller's other reads.
/// - `explain` starts where a packet starts, with the interface it
///   arrived on, and resolving that to a network is the first thing
///   it does. Its answer therefore contains a network rather than
///   taking one, for the same reason
///   [`BindingStore::interface_owner`] does -- and reporting which
///   network an interface resolved to is half of what makes it a
///   diagnostic, because an interface attached to the wrong network
///   looks exactly like a binding that does not match.
/// - `history_everywhere` reads the history of every network at once,
///   which is a scope a watch may legitimately ask for. It is the one
///   method here with a network-named twin: [`ReadHandle::history`]
///   is the scoped read and is what a watch on one network uses.
///   Composing the wide answer out of the narrow one would mean
///   merging several networks' orders in the layer least able to
///   check that it merged them correctly, so the store does it. Every
///   event still names its network, and the interleaving still says
///   nothing about causality between them.
#[async_trait]
pub trait ReadHandle: Send {
    /// The position in the store's order that every answer from this
    /// handle is consistent with.
    ///
    /// Serves demand 2, and it is the half that a consumer resuming a
    /// stream needs: this is the cursor to resume at, and it is
    /// exactly the position the answers below describe.
    fn cursor(&self) -> &Cursor;

    /// Every network in the store, at this handle's position.
    ///
    /// Store-global, for the reason in this trait's doc comment.
    async fn networks(&self) -> Result<Vec<Network>>;

    /// The network `network`, or `None` if there is no such network
    /// at this handle's position.
    async fn network(&self, network: &str) -> Result<Option<Network>>;

    /// Every interface `network` has claimed, at this position.
    ///
    /// Serves demand 4: the listing is scoped by the network asked
    /// for, and every row returned names the network it came from so
    /// that a layer above can check the two agree.
    async fn attachments(&self, network: &str) -> Result<Vec<Attachment>>;

    /// `network`'s claim on `ifname` in `namespace`, or `None`.
    ///
    /// `None` when another network holds the interface, because the
    /// question was asked within one network and an answer from
    /// another one would be the leak this store is built to prevent.
    /// [`ReadHandle::interface_owner`] is how a caller asks the
    /// question that has no network at this same position, and
    /// [`BindingStore::interface_owner`] is how the datapath asks it
    /// without opening a view at all.
    async fn attachment(
        &self,
        network: &str,
        namespace: &str,
        ifname: &str,
    ) -> Result<Option<Attachment>>;

    /// Which network, if any, has claimed `ifname` in `namespace`, at
    /// this handle's position.
    ///
    /// Store-global, for the reason in this trait's doc comment. The
    /// twin of [`BindingStore::interface_owner`] rather than a
    /// duplicate of it, and the difference is which question each is
    /// asked: that one is the datapath's, per packet, where a view
    /// would cost a thread apiece; this one is asked by a caller that
    /// is reading other things at the same position and needs the
    /// answer to agree with them. A caller that resolved an interface
    /// here and then read the attachment through this handle is
    /// answered about one instant, where two separate reads could
    /// describe two states that were never true together.
    async fn interface_owner(&self, namespace: &str, ifname: &str) -> Result<Option<Attachment>>;

    /// Every range `network` owns, lowest address first.
    ///
    /// Ordered by address rather than by name because every consumer
    /// of this list is looking for the range an address falls in, and
    /// an order the store did not fix is one each caller would sort
    /// again.
    async fn address_ranges(&self, network: &str) -> Result<Vec<AddressRange>>;

    /// `network`'s range called `name`, or `None`.
    async fn address_range(&self, network: &str, name: &str) -> Result<Option<AddressRange>>;

    /// Every binding `network` has configured, by selector.
    ///
    /// Serves demand 4, and in the order of the key rather than of
    /// the precedence between selector kinds: precedence decides a
    /// lookup, where a listing is what an operator reads to see what
    /// is configured.
    async fn bindings(&self, network: &str) -> Result<Vec<Binding>>;

    /// `network`'s binding for `selector`, or `None`.
    ///
    /// The same selector in another network is a different binding
    /// and is not returned here, which is the whole of why a selector
    /// is a parameter beside a network and not an identity on its
    /// own.
    async fn binding(&self, network: &str, selector: &Selector) -> Result<Option<Binding>>;

    /// Which of `network`'s bindings applies to a client presenting
    /// `identity`.
    ///
    /// This is the lookup the whole store is shaped around. The
    /// client's attributes are consulted in a precedence order this
    /// project fixed and published -- no standard specifies one --
    /// and the first that has a binding configured in this network
    /// wins.
    ///
    /// The binding that comes back carries the selector it was found
    /// under, which is how a consumer is told *which* selector
    /// matched. That is not a nicety. Because the order is this
    /// project's own invention, a consumer has no way to check that
    /// its understanding of the order agrees with the daemon's except
    /// by being told which rule was applied -- so an operator who
    /// configured a reservation against a hardware address and is
    /// told that a vendor class matched has found a precedence
    /// problem before a user does.
    ///
    /// `None` means this network has no binding for anything the
    /// client presented, which is a complete answer and not a
    /// failure: a network may legitimately configure nothing for a
    /// client it has never seen.
    async fn lookup_binding(
        &self,
        network: &str,
        identity: &ClientIdentity,
    ) -> Result<Option<Binding>>;

    /// Which of `network`'s bindings applies to a client presenting
    /// `identity` on an interface the caller asserts belongs to
    /// `network`.
    ///
    /// Serves demand 4, and it is the one read in the store where the
    /// cross-network check can fire on data rather than on a defect.
    /// The network comes from the caller -- a path that names it, a
    /// request's context -- while the interface's network comes from
    /// the store, so the two can disagree. A request whose arrival
    /// interface resolved to one network while the answer would have
    /// come from another is exactly the thing
    /// [`BindingStore::cross_network_answers`] counts, and it is
    /// refused rather than answered.
    ///
    /// An interface no network has claimed is reported as not found,
    /// because nothing crossed between networks and the fault is a
    /// different one. Note the contrast with
    /// [`ReadHandle::attachment`], which answers `None` for an
    /// interface another network holds: that read asks whether a
    /// network has an interface, and no is a legitimate answer, where
    /// this one asserts that it does in order to be answered for a
    /// client on it.
    async fn lookup_binding_on_interface(
        &self,
        network: &str,
        namespace: &str,
        ifname: &str,
        identity: &ClientIdentity,
    ) -> Result<Option<Binding>>;

    /// What the store would answer a client presenting `identity` on
    /// this interface, with no packet involved.
    ///
    /// Store-global, for the reason in this trait's doc comment. The
    /// answer says which network the interface resolved to, which
    /// binding would be returned, which selector matched it, and
    /// which selectors would have been consulted in what order -- so
    /// an operator or a test can ask the question the project's
    /// failure mode otherwise only answers hours later inside
    /// somebody's guest.
    ///
    /// It is the same code path as the lookup above with the packet
    /// replaced by its parameters, and deliberately so: a diagnostic
    /// that reimplemented the matching could agree with the
    /// documentation while the datapath did something else, which
    /// would make it worse than having none.
    async fn explain(
        &self,
        namespace: &str,
        ifname: &str,
        identity: &ClientIdentity,
    ) -> Result<Explanation>;

    /// Every lease in `network`, lowest address first.
    ///
    /// Serves demand 4. Expired leases are included, each saying so,
    /// because an address that is free and still remembered is the
    /// thing an operator most needs to see and because hiding them
    /// would make a sweep's effect invisible.
    async fn leases(&self, network: &str) -> Result<Vec<Lease>>;

    /// The lease on `address` in `network`, or `None` if there has
    /// never been one or it has been revoked or swept.
    ///
    /// Serves demand 4. A lease whose instant has passed is returned,
    /// marked expired, rather than treated as absent: nothing holds
    /// the address, and that is a different fact from nothing having
    /// held it.
    async fn lease(&self, network: &str, address: std::net::Ipv4Addr) -> Result<Option<Lease>>;

    /// Every lease in `network` held by a client presenting
    /// `identity`.
    ///
    /// Serves demand 4, and it is the query the resource model asks
    /// for by name -- "answering 'what does this client hold' is the
    /// thing the existing consumer cannot do today". It is a store
    /// operation rather than a filter a caller applies to a list of
    /// everything, which is the difference between an indexed read
    /// inside one network and a listing a caller could accidentally
    /// take across two.
    ///
    /// The answer is a list because a lease is keyed by address: a
    /// client moving from one address to another holds both for a
    /// moment, and that is the case the key exists to allow. It is
    /// ordered by the precedence of the attribute each lease was
    /// recorded against and then by address, so a caller that wants
    /// one lease may take the first and get the same one every time.
    ///
    /// Expired leases are included, flagged. A lapsed lease is how
    /// the store remembers which address a client used to have, which
    /// is a step of the address selection order, so hiding it would
    /// hide the input to that step.
    async fn leases_held_by(&self, network: &str, identity: &ClientIdentity) -> Result<Vec<Lease>>;

    /// Everything `network` holds, as one event per resource, read at
    /// this handle's position.
    ///
    /// Serves demands 2, 4 and 5, and it is the first half of the
    /// contract a watching consumer is held to. The snapshot is read
    /// at a single position -- it is this view, so it is a consistent
    /// view and not a walk that races mutations -- and it carries that
    /// position with it. A stream that then resumes at exactly that
    /// position has no gap to lose an event in and no overlap to
    /// deduplicate, because the snapshot is everything up to and
    /// including it and a resume asks for what came after.
    ///
    /// Every event names its network, including here where the caller
    /// named one. A handler that learned to infer it is wrong the day
    /// somebody widens the question.
    ///
    /// A snapshot is of one network because everything in it is; a
    /// consumer watching several takes one per network from the same
    /// handle, which is the same position for all of them and so the
    /// same guarantee. A network this view does not hold is refused
    /// rather than answered with an empty snapshot: the act a consumer
    /// performs on a complete snapshot is to delete whatever the store
    /// did not mention, so "there is no such network" and "this
    /// network has nothing in it" must not share an answer.
    async fn snapshot(&self, network: &str) -> Result<Snapshot>;

    /// What happened in `network` after `after`, or why it cannot be
    /// told.
    ///
    /// Serves demands 1, 4 and 5, and it is the second half of the
    /// watch contract. A position inside the retained history is
    /// answered with every event after it, in order, **including the
    /// intermediate states**: a lease created and then released while
    /// a consumer was away produces both events and not neither,
    /// because a consumer that was holding the earlier state would
    /// otherwise never see it end.
    ///
    /// A position that cannot be resumed from is answered with which
    /// of the three refusals applies -- the events after it have been
    /// evicted, its epoch belongs to another store, or it is a
    /// position this store has never issued. Each is a value rather
    /// than an error with a sentence in it, because the layer above
    /// turns each into its own `resync` reason, and a consumer that
    /// had to parse a message to tell them apart would stop being
    /// able to the day the message was reworded. [`History`] is where
    /// each is described.
    ///
    /// The events run up to this handle's own position, which the
    /// answer carries, so reading a snapshot and then resuming from
    /// its position joins exactly: no event is delivered twice and
    /// none is skipped.
    ///
    /// The order events come back in is the order the store applied
    /// them, and within one network that order is meaningful. Across
    /// networks it is **not causality**: two networks' events are
    /// interleaved by nothing more than when they arrived, and a
    /// consumer that reads "this happened because of that" out of two
    /// adjacent positions in different networks has invented a
    /// relationship the store never claimed. This layer can only say
    /// so, which is why it says so here.
    async fn history(&self, network: &str, after: &Cursor) -> Result<History>;

    /// What happened anywhere in the store after `after`, or why it
    /// cannot be told.
    ///
    /// Store-global, for the reason in this trait's doc comment: the
    /// scope of a watch may be every network, and merging the
    /// per-network reads to serve it belongs here rather than above.
    /// Everything [`ReadHandle::history`] says applies, and the
    /// warning about causality applies most of all -- this is the read
    /// whose answer interleaves networks, so it is the one from which
    /// a consumer could most easily invent a relationship between
    /// them.
    async fn history_everywhere(&self, after: &Cursor) -> Result<History>;

    /// Every zone `network` publishes, most specific first.
    ///
    /// Serves demand 4. The order is the one the question "which of
    /// this network's zones covers this name" is answered in: a zone
    /// whose suffix is inside another's is strictly longer than it, so
    /// the first zone whose suffix a name ends in is the most specific
    /// by construction rather than by a comparison each caller writes
    /// again.
    async fn zones(&self, network: &str) -> Result<Vec<Zone>>;

    /// `network`'s zone for `suffix`, or `None`.
    ///
    /// The same suffix in another network is a different zone and is
    /// not returned here, which is the whole of why a suffix is a
    /// parameter beside a network and not an identity on its own.
    async fn zone(&self, network: &str, suffix: &str) -> Result<Option<Zone>>;

    /// Every record an operator wrote into `network`'s zones, in the
    /// order of the key.
    ///
    /// Serves demand 4, and in the key's order rather than any order a
    /// lookup walks: a listing is what an operator reads to see what
    /// is configured, and a name's several records are a set rather
    /// than a precedence.
    async fn static_records(&self, network: &str) -> Result<Vec<StaticRecord>>;

    /// Every record `network` holds for `name`.
    ///
    /// Serves demand 4, and it is the probe a forward query is
    /// answered from. A list rather than a record, because one name
    /// legitimately holds several.
    ///
    /// A `name` that is not a DNS name at all is answered with
    /// nothing held rather than refused, and the asymmetry with the
    /// writes above is deliberate: this is the read a query from the
    /// wire reaches, the name in it was chosen by whoever sent the
    /// packet, and a store that returned an error there would let an
    /// unauthenticated byte reach an error path.
    async fn static_records_named(&self, network: &str, name: &str) -> Result<Vec<StaticRecord>>;

    /// Every name `network` answers for `address`.
    ///
    /// Serves demand 4, and it is the probe a reverse query is
    /// answered from -- the one read of the records that the resource's
    /// own identity cannot serve, the name leading it. Several names
    /// may point at one address, so this is a list too.
    async fn static_records_for_address(
        &self,
        network: &str,
        address: std::net::Ipv4Addr,
    ) -> Result<Vec<StaticRecord>>;

    /// `network`'s record of `data` for `name`, or `None`.
    ///
    /// The whole identity is the question, because the whole of a
    /// static record is its identity: a caller holding one holds the
    /// thing itself, and this is how it learns whether the store still
    /// does.
    async fn static_record(
        &self,
        network: &str,
        name: &str,
        data: &RecordData,
    ) -> Result<Option<StaticRecord>>;

    /// Who holds the one-label client name `name` in `network`, if
    /// anybody.
    ///
    /// Serves demand 4, and it is the precedence between the three
    /// sources of a name, applied at this handle's position: a record
    /// an operator wrote into one of the network's zones, then a
    /// binding with this hostname, then the live lease that got the
    /// name first. The first that holds it is the whole answer.
    ///
    /// The DHCPv4 front-end asks this to decide whether to tell a
    /// client its name was taken: an acknowledgement echoes the name
    /// back only where the answer here is the client's own lease.
    /// Echoing it to a client whose name another holder has is telling
    /// the client something untrue, which is what the reference
    /// implementation was measured doing to the client it had just
    /// dispossessed.
    ///
    /// The precedence is evaluated **here, on the read**, and not
    /// where a name is written. That is what makes it reversible: a
    /// binding configured after a lease has taken the same name takes
    /// the name back at the next read, with nothing sweeping the lease
    /// and nothing restarted. A name that is not one label, or not a
    /// name at all, is nobody's rather than a refusal, for the reason
    /// [`ReadHandle::static_records_named`] gives.
    async fn client_name_holder(&self, network: &str, name: &str) -> Result<Option<NameAnswer>>;

    /// What `network` answers for the owner name `name`, if anything.
    ///
    /// Serves demand 4, and it is the forward probe a DNS front-end
    /// asks per query: the addresses the name answers with, and which
    /// of the three sources they came from, so that a caller can give
    /// a record derived from a lease a different lifetime from one an
    /// operator configured without asking a second question.
    ///
    /// A name outside every zone of this network is nothing held, and
    /// so is a name that is not a name. The precedence is
    /// [`ReadHandle::client_name_holder`]'s, this being the same rule
    /// asked with a whole owner name rather than with a label.
    async fn published_name(&self, network: &str, name: &str) -> Result<Option<NameAnswer>>;

    /// What `network` answers for `address`, if anything.
    ///
    /// Serves demand 4, and it is the reverse probe a DNS front-end
    /// asks per query: [`ReadHandle::published_name`] asked from the
    /// other side. The three sources of a name are reached by address
    /// -- a record by the index over its data, a binding by the index
    /// over its address, a lease by its own primary key -- and each
    /// name they offer is put to the forward probe and kept only if the
    /// forward answer carries this address back.
    ///
    /// So the precedence is not written twice, and the name a reverse
    /// query is answered with is a name whose own address record is
    /// this address at this instant. That is the property worth having:
    /// a reverse rule of its own could answer with a name the forward
    /// rule gives to another machine, which is a wrong answer in the
    /// direction people put into access-control lists.
    ///
    /// The [`NameAnswer`] is the forward one, so the origin comes with
    /// it and a reverse record derived from a lease can be given the
    /// same lifetime as the forward one without a second question.
    /// Where several names answer with the address, the precedence
    /// decides: an operator's record, then a binding's host name, then
    /// a client's own.
    async fn published_address(
        &self,
        network: &str,
        address: std::net::Ipv4Addr,
    ) -> Result<Option<NameAnswer>>;

    /// Every resolver `network` forwards to, lowest address first.
    ///
    /// Serves demand 4. An empty list is a complete answer and the
    /// configuration that does not forward: a network authoritative
    /// for its own names and nothing else needs no switch, just no
    /// resolvers.
    async fn upstream_resolvers(&self, network: &str) -> Result<Vec<UpstreamResolver>>;

    /// `network`'s resolver at `address`, or `None`.
    async fn upstream_resolver(
        &self,
        network: &str,
        address: std::net::Ipv4Addr,
    ) -> Result<Option<UpstreamResolver>>;

    /// Every DHCP option `network` configures a value for, lowest
    /// code first.
    ///
    /// Serves demand 4, and it is the whole of what a front-end asks
    /// of this table: the question is "every option this network
    /// sets", answered once per reply it builds, which is why the
    /// primary key's leading column is the only index there is. An
    /// empty list is a complete answer and the configuration that
    /// derives every value from the interface a request arrived on.
    ///
    /// The code order is the key's and is a statement about this list
    /// rather than about a reply. Where each option goes in a reply is
    /// the front-end's, and for the five codes that have no derived
    /// value it is the front-end's *choice*: the reference
    /// implementation's own order is the reverse of the order the
    /// options appeared in its configuration, which is a fact about
    /// that implementation rather than about the protocol and is not
    /// something this table could reproduce -- a row has no
    /// configuration order. So a caller that read this list as a
    /// packet's layout would have invented one.
    async fn dhcp_options(&self, network: &str) -> Result<Vec<DhcpOption>>;

    /// What `network` answers for the DHCP option `code`, or `None`.
    ///
    /// Serves demand 4. A front-end never asks this -- it reads the
    /// whole collection once per reply it builds -- and what does is
    /// an operator reading back the one code they are about to
    /// change, which is also the position a change has to be made
    /// against. `None` is the configuration in which the code is
    /// answered as the front-end derives it, and is an answer rather
    /// than an absence of one.
    async fn dhcp_option(&self, network: &str, code: DhcpOptionCode) -> Result<Option<DhcpOption>>;

    /// Every name `network` sends to a resolver instead of answering,
    /// by name and then by address.
    ///
    /// Serves demand 4, and it is the whole of what a front-end asks
    /// of this table: the question is "every name this network
    /// forwards", asked once when a catalog is built, which is why
    /// the primary key's leading column is the only index there is.
    /// An empty list is a complete answer and the configuration in
    /// which every name inside the network's zones is answered out of
    /// the zone.
    ///
    /// The order is the key's and is not a precedence. Which row
    /// covers a query is decided by how many labels of it the row's
    /// name matches, longest first, so a caller walking this list and
    /// stopping at the first name the query ends in would answer from
    /// a shallower row than the operator configured. The front-end
    /// that routes by it does the matching in one place and says so
    /// there.
    async fn forward_names(&self, network: &str) -> Result<Vec<ForwardName>>;

    /// One name `network` sends to one resolver, or `None`.
    ///
    /// Serves demand 4. Both halves of the identity are parameters
    /// because both are in the key: one name sent to two resolvers is
    /// two rows, so a read naming the name alone would be naming a
    /// set. A front-end never asks this either; what does is an
    /// operator reading back the row they are about to remove, which
    /// is where the position a removal is made against comes from.
    async fn forward_name(
        &self,
        network: &str,
        name: &str,
        address: std::net::Ipv4Addr,
    ) -> Result<Option<ForwardName>>;

    /// One value for `network`'s configuration, at this position.
    ///
    /// Serves demand 4. A consumer holding a mirror compares this
    /// instead of diffing everything, and a mismatch means "resync"
    /// rather than "investigate" -- which is the direct replacement
    /// for re-deriving what the daemon should have done and comparing
    /// that with what it did.
    ///
    /// It covers what an operator configured and not the leases in the
    /// network, and it is opaque. [`Digest`] says why for both, and
    /// the property that matters is that a change in another network
    /// cannot move it: a value derived from the store's position would
    /// satisfy every other requirement here and fail that one.
    ///
    /// A network this view does not hold is refused rather than given
    /// a digest of nothing, for the reason
    /// [`ReadHandle::snapshot`] is: a consumer whose network has been
    /// deleted has not been told that its mirror is still correct.
    async fn digest(&self, network: &str) -> Result<Digest>;
}
