//! Which answer a request gets, and from which network.
//!
//! The dispatch below is the whole of the front-end's behaviour, so
//! the order of its steps is written out rather than left to be
//! reconstructed:
//!
//! 1. a relayed request is dropped, before the store is asked
//!    anything, because answering one needs a subnet model this
//!    front-end does not have;
//! 2. the arrival interface is resolved to a network, and an interface
//!    no network has claimed is a refusal with a name on it;
//! 3. what the client presents becomes an identity the store will
//!    match, with any attribute the store would not hold left out and
//!    recorded;
//! 4. the message decides the rest.
//!
//! Every question after step 2 names that network. There is no path
//! through this file that asks the store about an address or a client
//! without one.
//!
//! # What each message gets
//!
//! | Message | Answer |
//! |---------|--------|
//! | DISCOVER | an OFFER, of the address a binding reserves for this client if one does, and otherwise of the address the store chooses |
//! | REQUEST naming this server | an ACK if the address it names is one this network may give this client, and a NAK if it is not |
//! | REQUEST naming another server | nothing: it is not this server's to answer |
//! | REQUEST naming no server, with `ciaddr` set | an ACK from a renewal, and a NAK when the store refuses because the lease has lapsed or another client holds it |
//! | REQUEST naming no server, with the address in option 50 | the same, except that a client this network has no record of at all gets silence, which RFC 2131 section 4.3.2 makes a MUST, and a client naming the address its own reservation holds is given it |
//! | RELEASE | the lease revoked, and no reply, the protocol specifying none |
//! | DECLINE | the lease revoked, a line in the log, and no reply |
//! | INFORM | an ACK carrying the derived configuration, with no address, no lease time and no lease written |
//!
//! Two of those are deliberately the cheap answer, and both are
//! recorded as such where the daemon's behaviour is documented rather
//! than only here. A DECLINE revokes the lease and logs, so the
//! address returns to the pool and may be offered again, which loops
//! if the conflict is permanent; stopping it needs an exclusion the
//! store does not hold. And a relayed request is dropped rather than
//! served, which is a refusal and not an omission.
//!
//! # The one question the store has no method for
//!
//! A REQUEST names an address, and whether the client may have it is
//! not the question the store's allocation answers. `allocate_lease`
//! *chooses* an address for a client that has none and refuses one a
//! binding reserves or that lies outside every range;
//! `acquire_lease` asserts an address somebody else chose and
//! deliberately consults neither, because its other caller is an
//! operator configuring a reservation outside every pool. Neither is
//! "may this client have the address it just asked for".
//!
//! So that question is answered here, from facts read out of the
//! store: the binding that reserves an address for this client, the
//! network's ranges compared using the store's own containment, and
//! the addresses this network's other bindings reserve. It is not a
//! second implementation of selection -- nothing here chooses an
//! address -- and the reason it cannot be skipped is that
//! `acquire_lease` would otherwise hand a client an address outside
//! every pool, or one held for a machine that is switched off.

use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};

use teneral_store::{
    AddressRange, Binding, BindingStore, ClientIdentity, DhcpOption, Error as StoreError,
    NameOrigin, Network, Zone, is_derived_label,
};

use crate::decide::ACTOR;
use crate::decide::domain::domain_choice;
use crate::decide::egress::{Egress, Reply};
use crate::decide::error::{Error, Result};
use crate::decide::identity;
use crate::decide::options::configured_options;
use crate::decide::outcome::{Decided, Note, Outcome, Silence};
use crate::wire::{
    Answer, ClientName, LeaseSeconds, NetworkFacts, Request, RequestKind, ServerFacts,
};

/// How many relays the log suppression remembers.
///
/// Bounded, and the bound is the point rather than tidiness: the key
/// comes out of a packet, so a record with no limit is memory whose
/// size a sender chooses. At the limit the oldest entry is forgotten,
/// which may cost a second line about a relay last seen long ago --
/// the cheaper of the two failures by a wide margin.
const RELAYS_REMEMBERED: usize = 64;

/// Where a request arrived, and what that interface says about this
/// server.
///
/// The namespace and the interface name are the attachment's identity
/// in the store, and the interface with no namespace of its own is
/// attached under `root`. [`ServerFacts`] is the address and prefix the
/// interface was observed to hold, which is where four of the nine
/// options an answer carries come from. It is a parameter rather than
/// something this layer holds because reading an interface is
/// observation and not state: nothing is remembered between packets,
/// which is what keeps a front-end free of per-network state of its
/// own.
#[derive(Clone, Copy, Debug)]
pub struct Arrival<'a> {
    /// The namespace the interface is named within.
    pub namespace: &'a str,
    /// The interface the datagram arrived on.
    pub ifname: &'a str,
    /// What that interface says about this server.
    pub server: ServerFacts,
}

/// An address a network is about to give a client, for how long, what
/// the client asked to be called and what its network configures.
///
/// The first two travel together because neither is an answer without
/// the other: a lease written for one duration and announced with
/// another is the silently wrong answer this project exists to
/// prevent. The other two are here because they are the rest of what
/// an answer about this address carries, and passing them beside it
/// made a function of eight parameters whose grouping a reader had to
/// reconstruct.
struct Grant {
    /// The address to write the lease against and to answer with.
    address: Ipv4Addr,
    /// The duration to write it for, which is also option 51.
    lease: LeaseSeconds,
    /// The name the client asked to be called, where this network
    /// accepts one and the value is a name at all.
    ///
    /// Travels with the address because it is written in the same
    /// statement as the lease, and because whether it may be echoed
    /// back is a question about this address: a name is the client's
    /// to be told only where this network answers with it for the
    /// address being granted.
    name: Option<String>,
    /// What this network's own rows say an answer carries: the suffix
    /// of the one zone it publishes, where it publishes exactly one,
    /// and a value for every option code it configures.
    facts: NetworkFacts,
}

/// The front-end's decisions, over one store.
///
/// Holds no per-network state. The one thing it remembers between
/// packets is which relays have already been named in the log, which
/// is not an answer to anything and is keyed by the interface as well
/// as by the relay.
pub struct Decider<E: Egress> {
    /// The source of truth for every answer.
    store: Arc<dyn BindingStore>,
    /// Where an answer goes.
    egress: E,
    /// The relays already reported.
    relays: Mutex<Reported>,
}

impl<E: Egress> Decider<E> {
    /// Decide for this store, and send through this egress.
    pub fn new(store: Arc<dyn BindingStore>, egress: E) -> Self {
        Decider {
            store,
            egress,
            relays: Mutex::new(Reported::default()),
        }
    }

    /// The egress this decider sends through.
    ///
    /// For the datapath, which owns the socket it passed in, and for a
    /// test, which reads what the recorder it passed in was given.
    pub fn egress(&self) -> &E {
        &self.egress
    }

    /// Answer `request`, which arrived at `arrival`.
    ///
    /// The answer, if there is one, has already been handed to the
    /// egress by the time this returns: there is no state in which
    /// this layer has decided to acknowledge an address and the client
    /// has not been told, because the store commits durably before it
    /// returns a lease and the send follows the commit.
    pub async fn answer(&self, arrival: &Arrival<'_>, request: &Request) -> Result<Decided> {
        // Carried up from the parser, which drops an option whose
        // value will not decode and answers anyway. The code is worth
        // a line because a binding configured against that option will
        // not match, and "the client did not send it" and "we could
        // not read it" are different diagnoses.
        let mut notes: Vec<Note> = request
            .not_understood
            .iter()
            .map(|dropped| Note::OptionNotUnderstood { code: dropped.code })
            .collect();

        if !request.relay_address.is_unspecified() {
            let relay = request.relay_address;
            if self.first_sighting_of(arrival, relay) {
                notes.push(Note::RelayedRequestDropped { relay });
            }

            return Ok(Decided {
                outcome: Outcome::Silent(Silence::Relayed { relay }),
                notes,
            });
        }

        // The interface is the whole of what says which network a
        // packet belongs to, and two networks may legitimately hold
        // the same addresses, so nothing below this line is asked
        // without the network this returned.
        let claimed = self
            .store
            .interface_owner(arrival.namespace, arrival.ifname)
            .await?;
        let Some(attachment) = claimed else {
            notes.push(Note::InterfaceNotClaimed {
                namespace: arrival.namespace.to_owned(),
                ifname: arrival.ifname.to_owned(),
            });

            return Ok(Decided {
                outcome: Outcome::Silent(Silence::InterfaceNotClaimed),
                notes,
            });
        };
        let network = attachment.network.as_str();

        let presented = identity::presented(request);
        let unidentifiable = presented.is_empty();
        notes.extend(presented.notes);

        // An INFORM is answered without asking the store about the
        // client at all -- every option it carries comes from the
        // interface -- so it is the one message an unidentifiable
        // client can still be answered.
        if unidentifiable && request.kind != RequestKind::Inform {
            notes.push(Note::ClientNotIdentifiable);

            return Ok(Decided {
                outcome: Outcome::Silent(Silence::ClientNotIdentifiable),
                notes,
            });
        }
        let client = &presented.identity;

        let outcome = match request.kind {
            RequestKind::Discover => {
                self.discover(arrival, request, network, client, &mut notes)
                    .await?
            }
            RequestKind::Request => match request.server_identifier {
                Some(server) => {
                    self.selecting(arrival, request, network, client, server, &mut notes)
                        .await?
                }
                None => {
                    self.renewing(arrival, request, network, client, &mut notes)
                        .await?
                }
            },
            RequestKind::Release => {
                self.giving_up(request, network, client, GivingUp::Released, &mut notes)
                    .await?
            }
            RequestKind::Decline => {
                self.giving_up(request, network, client, GivingUp::Declined, &mut notes)
                    .await?
            }
            // No lease, no lease time and no address: the client has
            // one already and asked for the rest of the configuration.
            RequestKind::Inform => {
                let view = self.store.read().await?;
                // Read per request like every other option, and
                // decided before it gets here: the suffix comes from
                // `domain_choice`, which carries the name rather than
                // a yes so that nothing can send one it did not
                // approve, and each option's value is already encoded
                // so that building the bytes cannot fail.
                let facts = network_facts(
                    &view.zones(network).await?,
                    &view.dhcp_options(network).await?,
                    &mut notes,
                );
                drop(view);

                self.send(
                    arrival,
                    request,
                    &Answer::inform(request, arrival.server, facts),
                )?
            }
        };

        Ok(Decided { outcome, notes })
    }

    /// A DISCOVER: offer this client an address in this network.
    async fn discover(
        &self,
        arrival: &Arrival<'_>,
        request: &Request,
        network: &str,
        client: &ClientIdentity,
        notes: &mut Vec<Note>,
    ) -> Result<Outcome> {
        let view = self.store.read().await?;
        let configured = view.network(network).await?;
        let accepts_names = accepts_client_names(&configured);
        let lease = lease_time(network, configured)?;
        let facts = network_facts(
            &view.zones(network).await?,
            &view.dhcp_options(network).await?,
            notes,
        );
        let reserved = view
            .lookup_binding_on_interface(network, arrival.namespace, arrival.ifname, client)
            .await?;
        drop(view);

        // Written with the lease even though an offer never echoes it,
        // which is what the reference implementation was measured
        // doing too: an offer commits a lease here, so the name the
        // client asked for belongs on it from the first write. Doing
        // it later would mean two clients asking for one name were
        // ordered by which of them sent its REQUEST first rather than
        // by which took the address first.
        let asked = asked_to_be_called(request, network, accepts_names, notes);

        let taken = match &reserved {
            // A reservation is an address an operator chose, so it is
            // asserted rather than allocated: it need not lie inside
            // any of the network's ranges, and the pool would not
            // offer it in any case.
            Some(binding) => {
                self.store
                    .acquire_lease(
                        &ACTOR,
                        network,
                        client,
                        binding.address,
                        i64::from(lease.seconds()),
                        asked.as_deref(),
                    )
                    .await
            }
            // Nothing configured, so the store chooses -- in the
            // specified order, honouring what the client asked for
            // only at its place in it.
            None => {
                self.store
                    .allocate_lease(
                        &ACTOR,
                        network,
                        client,
                        request.requested_address,
                        i64::from(lease.seconds()),
                        asked.as_deref(),
                    )
                    .await
            }
        };

        let offered = match taken {
            Ok((_, lease)) => lease.address,
            // The two refusals a network can honestly make: its pool
            // is empty or it has none, and the address reserved for
            // this client is in use by somebody else. Neither is a
            // reason to answer, and a server with nothing to offer
            // says nothing, which is what the protocol expects.
            Err(refused)
                if matches!(
                    refused,
                    StoreError::NoAddress { .. } | StoreError::Conflict { .. }
                ) =>
            {
                notes.push(Note::NothingToOffer {
                    network: network.to_owned(),
                    detail: refused.to_string(),
                });

                return Ok(Outcome::Silent(Silence::NothingToOffer));
            }
            Err(other) => return Err(other.into()),
        };

        self.send(
            arrival,
            request,
            &Answer::offer(request, arrival.server, offered, lease, facts),
        )
    }

    /// A REQUEST that names a server: the client is accepting one
    /// particular offer.
    async fn selecting(
        &self,
        arrival: &Arrival<'_>,
        request: &Request,
        network: &str,
        client: &ClientIdentity,
        server: Ipv4Addr,
        notes: &mut Vec<Note>,
    ) -> Result<Outcome> {
        // Another server on the same link was selected. Not a fault
        // and not worth a line: this is the protocol working, and a
        // log line per client of every other server on the bridge
        // would bury everything that is a fault.
        if server != arrival.server.address() {
            return Ok(Outcome::Silent(Silence::AnotherServerSelected { server }));
        }

        let Some(wanted) = request.requested_address else {
            notes.push(Note::AddressRefused {
                network: network.to_owned(),
                address: Ipv4Addr::UNSPECIFIED,
                detail: "the request selected this server and named no address".to_owned(),
            });

            return self.refuse(arrival, request);
        };

        let view = self.store.read().await?;
        let configured = view.network(network).await?;
        let accepts_names = accepts_client_names(&configured);
        let lease = lease_time(network, configured)?;
        let facts = network_facts(
            &view.zones(network).await?,
            &view.dhcp_options(network).await?,
            notes,
        );
        let reserved = view
            .lookup_binding_on_interface(network, arrival.namespace, arrival.ifname, client)
            .await?;
        let refusal = match &reserved {
            // An operator who reserved an address for this client said
            // which address it may have. Asking for another one in a
            // network where it has a reservation is refused rather
            // than granted alongside it.
            Some(binding) if binding.address == wanted => None,
            Some(binding) => Some(format!(
                "this network reserves {} for this client",
                binding.address
            )),
            None => {
                let ranges = view.address_ranges(network).await?;
                let bindings = view.bindings(network).await?;

                why_not_allocatable(wanted, &ranges, &bindings)
            }
        };
        drop(view);

        if let Some(detail) = refusal {
            notes.push(Note::AddressRefused {
                network: network.to_owned(),
                address: wanted,
                detail,
            });

            return self.refuse(arrival, request);
        }

        self.acquire_and_acknowledge(
            arrival,
            request,
            network,
            client,
            Grant {
                address: wanted,
                lease,
                name: asked_to_be_called(request, network, accepts_names, notes),
                facts,
            },
            notes,
        )
        .await
    }

    /// Give this client the address in `grant`, in this network, and
    /// acknowledge it.
    ///
    /// One method for the two paths that reach it -- a client
    /// accepting an offer, and a client naming the address its own
    /// reservation holds -- because the write and both answers are the
    /// same in each, and a second copy of them would be a second
    /// place for the conflict case to be got wrong.
    async fn acquire_and_acknowledge(
        &self,
        arrival: &Arrival<'_>,
        request: &Request,
        network: &str,
        client: &ClientIdentity,
        grant: Grant,
        notes: &mut Vec<Note>,
    ) -> Result<Outcome> {
        let Grant {
            address,
            lease,
            name,
            facts,
        } = grant;

        match self
            .store
            .acquire_lease(
                &ACTOR,
                network,
                client,
                address,
                i64::from(lease.seconds()),
                name.as_deref(),
            )
            .await
        {
            Ok(_) => {
                let echoed = self
                    .name_to_echo(network, address, name.as_deref(), notes)
                    .await?;

                self.send(
                    arrival,
                    request,
                    &Answer::acknowledge(request, arrival.server, address, lease, facts, echoed),
                )
            }
            // Another client holds it in this network. The client is
            // told so rather than left to time out, which is what
            // sends it back to a DISCOVER.
            Err(refused) if matches!(refused, StoreError::Conflict { .. }) => {
                notes.push(Note::AddressRefused {
                    network: network.to_owned(),
                    address,
                    detail: refused.to_string(),
                });

                self.refuse(arrival, request)
            }
            Err(other) => Err(other.into()),
        }
    }

    /// A REQUEST that names no server: the client is renewing,
    /// rebinding, or checking after a reboot that what it remembers is
    /// still its own.
    ///
    /// Three states and one path, because the store answers all three
    /// with the same question -- is there a live lease on this address
    /// in this network, held by this client. Where they part company
    /// is what a refusal means, and that division is RFC 2131 section
    /// 4.3.2's rather than this project's. A client with `ciaddr` set
    /// is telling this server it holds an address, so a network that
    /// does not agree says so. A client rebooting is *asking*, and
    /// where this network has no record of the client at all the
    /// section requires silence; see
    /// [`Silence::NoRecordOfThisClient`] for the reason, which is
    /// about what else is on the wire rather than about this client.
    async fn renewing(
        &self,
        arrival: &Arrival<'_>,
        request: &Request,
        network: &str,
        client: &ClientIdentity,
        notes: &mut Vec<Note>,
    ) -> Result<Outcome> {
        let Some(address) = renewed_address(request) else {
            notes.push(Note::AddressRefused {
                network: network.to_owned(),
                address: Ipv4Addr::UNSPECIFIED,
                detail: "the request named neither a server nor an address".to_owned(),
            });

            return self.refuse(arrival, request);
        };

        let view = self.store.read().await?;
        let configured = view.network(network).await?;
        let accepts_names = accepts_client_names(&configured);
        let lease = lease_time(network, configured)?;
        let facts = network_facts(
            &view.zones(network).await?,
            &view.dhcp_options(network).await?,
            notes,
        );
        drop(view);

        let asked = asked_to_be_called(request, network, accepts_names, notes);

        // No check against the ranges or the bindings here, and none
        // is needed: a renewal requires a live lease in *this* network
        // recorded against an attribute this client still presents,
        // which is a stronger statement than any of them. An address
        // this client holds in a different network is not found here,
        // which is the whole point.
        match self
            .store
            .renew_lease(
                &ACTOR,
                network,
                address,
                client,
                i64::from(lease.seconds()),
                asked.as_deref(),
            )
            .await
        {
            Ok(_) => {
                let echoed = self
                    .name_to_echo(network, address, asked.as_deref(), notes)
                    .await?;

                self.send(
                    arrival,
                    request,
                    &Answer::acknowledge(request, arrival.server, address, lease, facts, echoed),
                )
            }
            // The two refusals an identity can decide: no live lease,
            // because it lapsed or there never was one here, and a
            // lease another client holds.
            Err(refused)
                if matches!(
                    refused,
                    StoreError::NotFound { .. } | StoreError::Conflict { .. }
                ) =>
            {
                // The record this network holds may *agree* with the
                // client rather than contradict it: an operator
                // reserved this very address for it, and it has
                // either never held it or held it and let the lease
                // lapse. Section 4.3.2's division is between having
                // no record of a client and having one that says it
                // is wrong, and a reservation naming the address the
                // client named is neither -- so it is honoured. A
                // refusal here would send a client that asked for the
                // right address through a DISCOVER to be handed the
                // same one.
                if matches!(refused, StoreError::NotFound { .. })
                    && self.reserves(arrival, network, client, address).await?
                {
                    return self
                        .acquire_and_acknowledge(
                            arrival,
                            request,
                            network,
                            client,
                            Grant {
                                address,
                                lease,
                                name: asked,
                                facts,
                            },
                            notes,
                        )
                        .await;
                }

                // A rebooting client that this network has never
                // heard of is the one case the section makes a MUST,
                // and the record is asked for only here, on the path
                // that was about to refuse.
                if rebooting(request) && !self.has_a_record_of(arrival, network, client).await? {
                    return Ok(Outcome::Silent(Silence::NoRecordOfThisClient));
                }

                notes.push(Note::AddressRefused {
                    network: network.to_owned(),
                    address,
                    detail: refused.to_string(),
                });

                self.refuse(arrival, request)
            }
            Err(other) => Err(other.into()),
        }
    }

    /// The name to echo in an acknowledgement, if any.
    ///
    /// Asked after the lease is written and answered from the store,
    /// because what a client may be told it is called is not what it
    /// asked for: it is what this network answers with for the
    /// address it has just been given. The store settles that --
    /// a record an operator wrote beats everything, a binding's name
    /// beats any lease's, and between two leases the one that got
    /// there first keeps it -- and this echoes the name only where
    /// the answer is this client's own lease on this address.
    ///
    /// **This is where teneral diverges from the reference
    /// implementation on purpose.** It was measured acknowledging
    /// *both* clients of a contested name with option 12 carrying
    /// that name, so the one it had just dispossessed was told it
    /// held a name it no longer had, with nothing logged
    /// (`dns-client-name-collision-dispossesses-the-incumbent`).
    /// Teneral tells the loser nothing about a name it does not have,
    /// and logs the fact, which is the half of that behaviour a client
    /// can see.
    ///
    /// A read of its own, after the write rather than before it. The
    /// write is what makes this client's lease the incumbent or not,
    /// so a question asked before it would be asked about a state
    /// that no longer holds -- and a client renewing the name it
    /// already has would be told it had lost it.
    async fn name_to_echo(
        &self,
        network: &str,
        address: Ipv4Addr,
        asked: Option<&str>,
        notes: &mut Vec<Note>,
    ) -> Result<Option<ClientName>> {
        let Some(asked) = asked else {
            return Ok(None);
        };

        let view = self.store.read().await?;
        let holder = view.client_name_holder(network, asked).await?;
        drop(view);

        let held_here = holder.as_ref().is_some_and(|holder| {
            holder.origin == NameOrigin::Lease && holder.addresses() == [address]
        });
        if !held_here {
            notes.push(Note::ClientNameNotGiven {
                network: network.to_owned(),
                name: asked.to_owned(),
                detail: match &holder {
                    // The records and not the addresses: a label an
                    // operator took with an alias or a text record
                    // holds no address, and a note that said "at "
                    // with nothing after it would be a note that told
                    // an operator less than the store knew.
                    Some(holder) => format!(
                        "this network answers with it from a {}, holding {}",
                        holder.origin,
                        holder
                            .records
                            .iter()
                            .map(|record| format!("{} {}", record.record_type(), record.rdata()))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    // A label every zone this network publishes
                    // derives a name from. The store holds it back
                    // from every projection rather than answering
                    // with one, so saying nobody holds it would be
                    // true and would leave an operator looking for a
                    // collision that is not there.
                    None if is_derived_label(asked) => format!(
                        "every zone of this network derives {asked}.<suffix> itself, so no \
                         client is given the label"
                    ),
                    // Nobody holds it and this client was not given
                    // it either, which is what a network that stopped
                    // accepting client names between the write and
                    // this read looks like. Rare, and reported rather
                    // than guessed at.
                    None => "this network answers with it for nobody".to_owned(),
                },
            });

            return Ok(None);
        }

        // The name came through the store's own grammar, so the only
        // thing left that could refuse it here is the width of the
        // option's length byte, which that grammar already bounds.
        Ok(ClientName::new(asked))
    }

    /// Whether this network reserves `address` for this client.
    ///
    /// The sharper form of the question [`Decider::has_a_record_of`]
    /// asks: not whether the operator configured something for this
    /// client, but whether what they configured is the address the
    /// client is asking about. The lookup is the binding one, so an
    /// interface and a network that disagree refuse here as they do
    /// everywhere else rather than answering from the wrong network.
    async fn reserves(
        &self,
        arrival: &Arrival<'_>,
        network: &str,
        client: &ClientIdentity,
        address: Ipv4Addr,
    ) -> Result<bool> {
        let view = self.store.read().await?;
        let reserved = view
            .lookup_binding_on_interface(network, arrival.namespace, arrival.ifname, client)
            .await?;

        Ok(reserved.is_some_and(|binding| binding.address == address))
    }

    /// Whether this network has anything on record for this client.
    ///
    /// A lease it holds, live *or* lapsed, or a binding configured for
    /// it. Both are read from the store rather than decided here: the
    /// lease question is the store's own matching of a client against
    /// every attribute in its identity, and the binding question is
    /// the lookup that refuses rather than answers when the interface
    /// and the network disagree.
    ///
    /// A lapsed lease counts, and that is the whole point of asking
    /// this way. A client whose lease here ran out is a client this
    /// network knows, and what it believes about its address is wrong
    /// -- so it is told, where a client this network has never seen is
    /// not.
    ///
    /// Asked only on the path that is about to refuse, so an ordinary
    /// renewal costs nothing for it.
    async fn has_a_record_of(
        &self,
        arrival: &Arrival<'_>,
        network: &str,
        client: &ClientIdentity,
    ) -> Result<bool> {
        let view = self.store.read().await?;
        if !view.leases_held_by(network, client).await?.is_empty() {
            return Ok(true);
        }
        let reserved = view
            .lookup_binding_on_interface(network, arrival.namespace, arrival.ifname, client)
            .await?;

        Ok(reserved.is_some())
    }

    /// A RELEASE or a DECLINE: the client is giving an address up.
    ///
    /// One method for the two messages because the write is the same
    /// one, and the difference is what it means. A release is a client
    /// finishing with an address. A decline is a client saying the
    /// address this server just handed it is already in use by
    /// something the store knows nothing about, which is the clearest
    /// evidence a server ever gets that its belief about a network is
    /// wrong -- so it is always logged, including when there is
    /// nothing to revoke.
    ///
    /// Neither is answered. The protocol specifies no reply to either.
    async fn giving_up(
        &self,
        request: &Request,
        network: &str,
        client: &ClientIdentity,
        giving: GivingUp,
        notes: &mut Vec<Note>,
    ) -> Result<Outcome> {
        let address = given_up_address(request, giving);

        if giving == GivingUp::Declined {
            notes.push(Note::AddressDeclined {
                network: network.to_owned(),
                address,
            });
        }

        // Which leases this client holds *here*, asked of the store
        // rather than decided from the lease's recorded holder: the
        // store matches a client against every attribute in its
        // identity, ordered by the precedence each lease was recorded
        // against, and a second rule beside it would be a second
        // answer to the same question.
        let view = self.store.read().await?;
        let held = view.leases_held_by(network, client).await?;
        drop(view);

        let Some(lease) = held.into_iter().find(|lease| lease.address == address) else {
            notes.push(Note::AddressNotHeldHere {
                network: network.to_owned(),
                address,
            });

            return Ok(Outcome::Silent(Silence::NotThisClientsAddress { address }));
        };

        self.store
            .revoke_lease(&ACTOR, network, address, &lease.cursor)
            .await?;

        Ok(Outcome::Revoked { address })
    }

    /// A NAK: whatever the client asked for, it may not have it here.
    fn refuse(&self, arrival: &Arrival<'_>, request: &Request) -> Result<Outcome> {
        self.send(arrival, request, &Answer::refuse(request, arrival.server))
    }

    /// Encode an answer and hand it to the egress.
    ///
    /// The request goes with it because how a reply is addressed
    /// depends on something only the request says: whether the client
    /// already holds an address, and so whether ordinary routing can
    /// reach it at all. That decision belongs below this layer, and
    /// this is the layer that has the fact it turns on.
    fn send(&self, arrival: &Arrival<'_>, request: &Request, answer: &Answer) -> Result<Outcome> {
        let datagram = answer.encode();
        let reply = Reply::new(arrival, request, answer, &datagram);

        self.egress.send(&reply)?;

        Ok(Outcome::Sent(answer.kind()))
    }

    /// Whether this relay on this interface has not been reported yet.
    ///
    /// The lock is taken and released inside this call and never held
    /// across an await. A poisoned lock is read through rather than
    /// panicked on: the only thing it guards is which lines have been
    /// logged, and a panic here would take down a process serving
    /// every network in order to protect a log.
    fn first_sighting_of(&self, arrival: &Arrival<'_>, relay: Ipv4Addr) -> bool {
        let mut reported = self.relays.lock().unwrap_or_else(PoisonError::into_inner);

        reported.first_sighting(arrival.namespace, arrival.ifname, relay)
    }
}

/// Which of the two messages that give an address up this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GivingUp {
    /// A RELEASE.
    Released,
    /// A DECLINE.
    Declined,
}

/// The relays already named in the log.
///
/// A record of what has been said, not of what is true, which is why
/// it is allowed to forget. See [`RELAYS_REMEMBERED`] for the bound
/// and why there is one.
#[derive(Debug, Default)]
struct Reported {
    /// Oldest first, so that the one to forget is at the front.
    seen: VecDeque<(String, String, Ipv4Addr)>,
}

impl Reported {
    /// Whether this is the first sighting, recording it if it is.
    fn first_sighting(&mut self, namespace: &str, ifname: &str, relay: Ipv4Addr) -> bool {
        let already = self.seen.iter().any(|(seen_namespace, seen_ifname, seen)| {
            seen_namespace == namespace && seen_ifname == ifname && *seen == relay
        });
        if already {
            return false;
        }

        if self.seen.len() >= RELAYS_REMEMBERED {
            self.seen.pop_front();
        }
        self.seen
            .push_back((namespace.to_owned(), ifname.to_owned(), relay));

        true
    }
}

/// Whether this network accepts the name a client asks to be called.
///
/// A network the view cannot find is reported as not accepting one,
/// and the absence is not an error here: the caller is about to turn
/// the same value into a lease time, which is where a network that
/// has been deleted between two reads is refused by name. Deciding it
/// twice would be two places for the same fault.
fn accepts_client_names(configured: &Option<Network>) -> bool {
    configured
        .as_ref()
        .is_some_and(|network| network.accept_client_names)
}

/// The name this client asked to be called, as this network will have
/// it, or nothing.
///
/// Three outcomes and each is a decision rather than a failure. A
/// network that does not accept client names has none, with no line
/// in the log: that is the configuration working, and a line per
/// packet about it would bury the faults in a deployment that
/// configures every name itself. A client that sent no name has none
/// either. And a client that sent something that is not a name keeps
/// its lease and loses the name, with a line -- which is the ruling
/// the reference implementation was measured making about an option
/// whose value will not decode
/// (`dhcp-undecodable-option-value-still-answered`), and the one this
/// front-end already makes about an attribute the store would not
/// hold as a selector value.
///
/// The grammar is the store's ([`teneral_store::client_name`]) and is
/// deliberately not restated here. One label, letters, digits and
/// hyphens, no leading or trailing hyphen, at most sixty-three
/// octets, and no dot at all -- the last being what stops a client
/// writing itself into another zone, since the suffix is appended by
/// whatever publishes the name rather than sent by the client.
fn asked_to_be_called(
    request: &Request,
    network: &str,
    accepts: bool,
    notes: &mut Vec<Note>,
) -> Option<String> {
    let asked = request.hostname.as_deref()?;
    if !accepts {
        return None;
    }

    let name = teneral_store::client_name(asked);
    if name.is_none() {
        notes.push(Note::ClientNameNotGiven {
            network: network.to_owned(),
            name: asked.to_owned(),
            detail: "it is not one label of letters, digits and hyphens".to_owned(),
        });
    }

    name
}

/// How long this network holds the addresses it gives out.
///
/// The schema's default stands in for a network nobody has configured,
/// so there is no unset state here to handle. A network the interface
/// resolved to and the view cannot find is a different thing: it was
/// deleted between the two reads, and that is reported rather than
/// defaulted, because a default for a network that is not there would
/// be an answer invented about a network nobody has.
fn lease_time(network: &str, configured: Option<Network>) -> Result<LeaseSeconds> {
    let found = configured.ok_or_else(|| Error::NetworkGone {
        network: network.to_owned(),
    })?;

    Ok(LeaseSeconds::new(found.lease_seconds)?)
}

/// What `network`'s own rows say an answer from it carries.
///
/// One function because the two parts are carried together on every
/// answer that describes a configuration, and because an answer built
/// from one network's zones and another's option values would be an
/// answer nobody could reconstruct afterwards.
///
/// Both lists are read per request, like every other option, and
/// through one view so that the suffix and the option values come
/// from one position in the store's order rather than from two.
/// Nothing is remembered between packets, which is what keeps this
/// front-end free of per-network state of its own.
///
/// A function of the two lists rather than of the view, because a
/// `ReadHandle` is `Send` and not `Sync`: a borrow of one cannot
/// cross the await points of a task the daemon spawns, and the rows
/// can.
fn network_facts(zones: &[Zone], options: &[DhcpOption], notes: &mut Vec<Note>) -> NetworkFacts {
    NetworkFacts::new(
        domain_choice(zones).domain(),
        configured_options(options, notes),
    )
}

/// Why `wanted` is not an address this network may hand a client that
/// has no reservation, or `None` if it may.
///
/// Both facts come out of the store and neither is recomputed here:
/// containment is the range's own, and a reservation is a binding's
/// address. A client asking for an address outside every range is
/// asking for one the pool could never have offered it, and one a
/// binding reserves is being held for a machine that may simply be
/// switched off.
fn why_not_allocatable(
    wanted: Ipv4Addr,
    ranges: &[AddressRange],
    bindings: &[Binding],
) -> Option<String> {
    if !ranges.iter().any(|range| range.contains(wanted)) {
        return Some("it is outside every range this network allocates from".to_owned());
    }

    if bindings.iter().any(|binding| binding.address == wanted) {
        return Some("a binding in this network reserves it for another client".to_owned());
    }

    None
}

/// The address a REQUEST that names no server is about.
///
/// `ciaddr` first, which is where a client renewing or rebinding puts
/// the address it holds, and then the requested address option, which
/// is where a client checking after a reboot puts the address it
/// remembers with `ciaddr` still zero. Reading both is what makes one
/// path serve all three states.
fn renewed_address(request: &Request) -> Option<Ipv4Addr> {
    if !request.client_address.is_unspecified() {
        return Some(request.client_address);
    }

    request.requested_address
}

/// Whether a REQUEST that names no server comes from a client
/// checking after a reboot rather than one renewing or rebinding.
///
/// The fields are the ones RFC 2131 section 4.3.2 uses to tell the
/// states apart, and they are read here rather than inferred from
/// anything else: a rebooting client fills in the requested address
/// option with the address it remembers and leaves `ciaddr` zero,
/// while a client renewing or rebinding has `ciaddr` set. The server
/// identifier is already known to be absent on this path, which is
/// what rules out a client selecting an offer.
///
/// The distinction is worth a predicate of its own because what hangs
/// on it is a MUST: a rebooting client is asking a question, and one
/// renewing is making a statement.
fn rebooting(request: &Request) -> bool {
    request.client_address.is_unspecified() && request.requested_address.is_some()
}

/// The address a RELEASE or a DECLINE is about.
///
/// The two messages carry it in different fields, and the order below
/// is each message's own: a release puts the address in `ciaddr`, and
/// a decline puts the address it is refusing in the requested address
/// option with `ciaddr` left zero. The other field is read as a
/// fallback rather than refused, so a client that filled in the one
/// this message does not use is still understood.
///
/// The unspecified address is what a message naming neither comes to,
/// and nothing holds it, so such a message revokes nothing and says
/// so.
fn given_up_address(request: &Request, giving: GivingUp) -> Ipv4Addr {
    let (first, second) = match giving {
        GivingUp::Released => (
            Some(request.client_address).filter(|address| !address.is_unspecified()),
            request.requested_address,
        ),
        GivingUp::Declined => (
            request.requested_address,
            Some(request.client_address).filter(|address| !address.is_unspecified()),
        ),
    };

    first.or(second).unwrap_or(Ipv4Addr::UNSPECIFIED)
}
