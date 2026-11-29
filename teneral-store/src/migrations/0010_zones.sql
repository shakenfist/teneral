-- The names a network publishes: its zones, the records an operator
-- writes into them, and the resolvers it forwards everything else to.
--
-- Applied to a database that already carries every earlier resource,
-- the tokens, the actor columns and the network's lease time. As with
-- every migration here, this file is never edited once it has been
-- released: a change to the shape of these tables is a new file beside
-- it, because an edit here describes a database that only a fresh
-- install has ever had.
--
-- Every table here is STRICT, like every other table in this schema,
-- and every one of them is a child of `network` with
-- `ON DELETE RESTRICT`. A network with zones configured refuses to be
-- deleted rather than quietly discarding them, and the refusal names
-- what is in the way -- which matters more here than anywhere else in
-- the schema, because a zone that was silently dropped would take a
-- network's whole name space with it and the first symptom would be a
-- client resolving nothing.
--
-- Two networks may legitimately publish the same *name*, and that is
-- new in this schema. Up to here the collision every table was shaped
-- around was two networks using one address; from here a second axis
-- exists, because `printer.lan` in a home network and `printer.lan` in
-- a tenant network are two unrelated machines and an answer from the
-- wrong one is a working connection to somebody else's host. Every key
-- and every index below therefore leads with the network, and the
-- reasoning is the one `0002_resources.sql` gives for an attachment and
-- `0004_leases.sql` gives above `lease_by_holder`: a lookup that can be
-- answered without naming a network is the shape that serves one
-- network's answer to another, and no single-network test can see it.

-- A zone: the suffix a network is authoritative for, and how long the
-- records configured in it may be cached.
--
-- The primary key is `(network, suffix)`, which is the whole of the
-- resource's identity. The suffix on its own is not an identity and
-- there is no table in which it is one: two networks holding the same
-- suffix is the ordinary case rather than a conflict, so a key on the
-- suffix alone would refuse the configuration this daemon exists to
-- serve, and a unique index on it would do the same thing one layer
-- down.
--
-- One network may hold two zones, and one of them may be inside the
-- other -- `lan` and `guest.lan` together. That is not a contradiction
-- to refuse: a longer suffix is a more specific statement about a
-- narrower set of names, so the deeper zone is the answer for the names
-- it covers. What is refused is the same suffix twice in one network,
-- which would be two configured answers to one question, and that is
-- the key above.
--
-- The suffix is stored in the form a lookup compares, which is lower
-- case: a DNS name is case-insensitive, so `LAN` and `lan` name one
-- zone, and two rows for it would be two configurations of one thing
-- with nothing saying which a query would match. The canonical form is
-- produced on the way in, by the same function that validates it, and
-- a query name is canonicalised the same way before it is compared --
-- a query arrives in whatever case the client sent.
--
-- `ttl_seconds` is how long a resolver may cache a record this zone
-- publishes, and it is the only thing a zone configures beyond its
-- suffix. Everything else a zone answer carries is derived: the SOA's
-- MNAME is the suffix itself, its RNAME is `hostmaster.` prepended to
-- the suffix, its serial is the position of the most recent change
-- affecting the zone, and its five timers are fixed values. None of
-- those is a column, because nothing consumes a refresh or a retry
-- here -- there is no secondary and no zone transfer -- so they are
-- fields of a record that has to be well formed rather than parameters
-- anybody tunes. A zone that one day needs them gains columns then,
-- driven by the consumer that asked.
--
-- The CHECK is the bound the wire format imposes and no caller can be
-- trusted with. A TTL travels in a 32-bit field, but RFC 2181 section 8
-- requires the top bit to be zero and a receiver to treat a larger
-- value as zero -- so a number above 2^31-1 is one an operator could
-- write, read back, and see every resolver interpret as "do not cache
-- at all", which is the opposite of what they asked for. Zero itself is
-- legal and meaningful: it is what a record that may stop being true at
-- any moment carries.
--
-- There is deliberately no default. A network's lease time has one
-- because every network has to answer a client with some number whether
-- an operator chose it or not; a zone is created by an operator in one
-- call that says what it is, so there is no network in this database
-- that needs a TTL inventing for it.
CREATE TABLE zone (
    network TEXT NOT NULL REFERENCES network(name) ON DELETE RESTRICT,
    suffix TEXT NOT NULL,
    ttl_seconds INTEGER NOT NULL,
    cursor_seq INTEGER NOT NULL,
    written_by TEXT NOT NULL,
    PRIMARY KEY (network, suffix),
    CHECK (ttl_seconds >= 0),
    CHECK (ttl_seconds <= 2147483647)
) STRICT;

-- No index beside the primary key. The two questions asked of this
-- table are "the zone in this network with this suffix", which is the
-- key itself, and "every zone in this network", which is the key's
-- leading column -- and the second is also how a query name is
-- resolved to a zone, by walking that network's suffixes. An index on
-- the suffix alone would answer a third question, which networks
-- publish this suffix, and nothing should be asking it: that is the
-- lookup that serves one network's zone to another network's client.

-- A static record: a name an operator wrote into a zone, with the type
-- and the data that make up the answer.
--
-- The primary key is `(network, name, type, rdata)` and the record data
-- is in it deliberately. One name legitimately holds several records of
-- one type -- two addresses for one name is how a service is published
-- on two hosts -- so a key of `(network, name, type)` would make the
-- second of them overwrite the first, and an operator configuring two
-- answers would silently get one. Including the data makes each record
-- its own row, which is also what the resource model this schema
-- implements says the identity is.
--
-- The consequence is that a static record has no changeable part: every
-- column that is not bookkeeping is in the key, so a record whose data
-- moved is a different record. There is therefore no update operation
-- for one, and nothing is lost by its absence -- removing a row and
-- writing another says exactly what happened, which is what a consumer
-- applying the events has to be told anyway.
--
-- `name` is the whole owner name and not a label relative to a zone:
-- `printer.lan`, not `printer`. The zone a record belongs to is the
-- network's zone whose suffix the name ends in, which makes a record
-- that falls outside every zone a row that is configured and never
-- answered -- a thing the layer above refuses rather than the database,
-- because the set of zones can change under a record that was legal
-- when it was written. Stored canonically, lower case, for the reason
-- the zone's suffix is.
--
-- `type` is constrained to the types the front-end knows how to answer,
-- which today is `a` alone. The CHECK duplicates a list that also
-- exists in the code, exactly as `selector_kind` does in
-- `0003_bindings.sql`, and for the same reason: a type the front-end
-- cannot serve would be a record an operator configured, that the store
-- stored, and that no query would ever be answered from -- a configured
-- answer that is silently never given. The two lists are held together
-- by a test that writes every type the code knows through the engine
-- directly and asserts the table takes them all. A second type arrives
-- in the same commit as the code that answers it, which is the
-- discipline that keeps the column honest.
--
-- `rdata` is TEXT holding the record's presentation form -- for an `a`
-- record, the dotted quad -- and that is the one place in this schema
-- where an address is not an INTEGER. The reason the other columns are
-- integers does not apply here: the questions that make a dotted quad
-- wrong are "the lowest free address in this range" and "does this
-- range contain that address", and neither is ever asked of a record's
-- data. What is asked is equality, which is what makes this column a
-- key component, and the value has to be able to hold whatever a later
-- record type's data is. What keeps the equality sound is that the text
-- is canonical: the layer above parses an `a` record's data as an
-- address and writes back the one rendering of it, so `10.0.0.5` cannot
-- become two rows.
CREATE TABLE static_record (
    network TEXT NOT NULL REFERENCES network(name) ON DELETE RESTRICT,
    name TEXT NOT NULL,
    type TEXT NOT NULL,
    rdata TEXT NOT NULL,
    cursor_seq INTEGER NOT NULL,
    written_by TEXT NOT NULL,
    PRIMARY KEY (network, name, type, rdata),
    CHECK (type IN ('a'))
) STRICT;

-- Answering "which of this network's names point at this address",
-- which the primary key cannot: the name leads it, and a reverse
-- lookup has the address and wants the name.
--
-- The network leads this index, as every index in this schema does, and
-- here the alternative is worth spelling out because it is the one
-- somebody would reach for. An index on `(type, rdata)` would answer a
-- PTR query without naming a network at all -- and two networks
-- legitimately hold the same address, so what it would answer with is
-- whichever network's record the engine reached first. That is the
-- cross-network leak this whole schema is keyed to prevent, arriving as
-- an index rather than as a line of code, and every single-network test
-- would pass.
--
-- Deliberately not unique. Several names may point at one address --
-- a host and an alias to it -- and a unique index would refuse exactly
-- the configuration the key above was widened to allow.
CREATE INDEX static_record_by_rdata ON static_record (network, type, rdata);

-- An upstream resolver: somewhere a network sends the queries it is not
-- authoritative for.
--
-- The primary key is `(network, address)`. These are on the network
-- rather than anywhere global because state here is per-network unless
-- there is a reason it is not, and the reason two networks want
-- different upstreams is concrete: a home network forwards to whatever
-- its uplink offers, and a tenant network should forward nowhere at
-- all.
--
-- A network with no rows here does not forward, and that is the whole
-- of the switch. There is no column saying whether forwarding is on,
-- because an empty collection already says it and a flag beside it
-- would be a second place for the same fact to be wrong. It is also the
-- safe default: the alternative -- inheriting whatever the host's own
-- resolver configuration says -- would make every network a resolver
-- for whatever the host can reach, configured by nobody.
--
-- The address is one INTEGER holding its 32-bit value, with the same
-- two CHECK constraints every other address column in this schema
-- carries. There is no port column: a resolver is reached on port 53,
-- and a column for the one deployment that needs otherwise is a column
-- with no consumer. The day something asks, it is a new file beside
-- this one.
--
-- There is no ordering column either. The resolvers of a network are
-- read in address order, which is an order the key already gives for
-- nothing and which is the same on every read and in every test; a
-- preference between upstreams is a policy nobody has asked for, and
-- inventing one here would be inventing a fact about somebody's
-- network.
CREATE TABLE upstream_resolver (
    network TEXT NOT NULL REFERENCES network(name) ON DELETE RESTRICT,
    address INTEGER NOT NULL,
    cursor_seq INTEGER NOT NULL,
    written_by TEXT NOT NULL,
    PRIMARY KEY (network, address),
    CHECK (address >= 0),
    CHECK (address <= 4294967295)
) STRICT;

-- No index beside the primary key. The only question asked of this
-- table is "every resolver this network forwards to", which is the
-- key's leading column, in the order the key already holds them in. An
-- index on the address alone would answer which networks forward to a
-- given resolver, which nothing should be asking and which is the same
-- shape of leak the index above warns about.
