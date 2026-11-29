-- The name a client asks to be called, and whether its network takes
-- one.
--
-- Applied to a database that already carries every resource, the
-- tokens, the actor columns, the network's lease time and its zones.
-- As with every migration here, this file is never edited once it has
-- been released: a change to the shape of these columns is a new file
-- beside it, because an edit here describes a database that only a
-- fresh install has ever had.
--
-- Two columns, and the order they are read in is the argument for
-- both. A DHCPv4 client may send a name it would like to be known by.
-- Up to here that name was parsed and discarded, so a client that
-- appeared on a network and took an address had no name anywhere --
-- which is the single most common question a home network is asked,
-- "what address is my laptop on". These columns are what makes it
-- answerable, and the switch comes first because it is what makes the
-- rest safe: the name is an unauthenticated value chosen by whoever
-- sent the packet, and a store that accepted one everywhere would be
-- letting a guest write into a name space an operator configured.

-- Whether this network accepts the name a client asks for.
--
-- Default off, and the default is the whole of the safety argument
-- rather than caution. Two consumers want opposite answers here. A
-- home network wants a client's own name, because nobody is going to
-- configure a binding for a phone. The other consumer writes the name
-- it wants into a binding and should never let a guest choose one: a
-- name is how one machine reaches another, so a tenant that could
-- claim a name could be reached in place of the machine the name was
-- written for. A column that defaulted on would hand the second
-- consumer that behaviour on upgrade, silently, which is the one
-- outcome no migration here may produce.
--
-- It is per network rather than a flag on the daemon for the reason
-- every other value here is: there is no configuration file, state is
-- per network unless there is a stated reason it is not, and one
-- process serves both of those consumers at once. A daemon-wide switch
-- would make the answer depend on which process a network happened to
-- be served by.
--
-- INTEGER with a CHECK of 0 or 1, which is how a boolean is spelled in
-- a schema that has no boolean type. Without the CHECK the column
-- accepts 2, and a reader comparing it against 1 would then answer
-- "no" for a row that plainly meant "yes".
--
-- SQLite needs a non-null default for a NOT NULL column added to a
-- table that already has rows, and the value that requirement forces
-- is the value this column should have: a network written before this
-- existed never accepted a client's name, so 0 records what was true
-- of it rather than choosing something new for it.
ALTER TABLE network
    ADD COLUMN accept_client_names INTEGER NOT NULL DEFAULT 0
    CHECK (accept_client_names IN (0, 1));

-- The name the client asked to be called, as it asked.
--
-- Nullable, because most clients send none and an address with no name
-- is a complete answer to the question a DHCP client asks. Absent and
-- empty are different states and only the first is legal, which is why
-- there is no empty-string default: a column that held `''` for "no
-- name" would make "has this client named itself" a comparison every
-- reader has to get right.
--
-- One label, validated above this file: letters, digits and hyphens,
-- no leading or trailing hyphen, at most sixty-three octets and no
-- dot. The CHECK here is the two bounds that are cheap to state and
-- that hold whatever writes the table -- not empty, and inside a
-- label's length -- for the reason every other CHECK in this schema
-- duplicates a rule the code also enforces: the constraint is what
-- holds if something writes this column without coming through the
-- store, and the code is what reports which value was wrong and why.
-- The dot is the one that matters most and it is not expressible here
-- as a bound; it is refused where the name arrives, and what it buys
-- is that a client cannot place itself in another network's zone or
-- deeper in its own, because it cannot send a dot at all.
--
-- The name is stored whether or not anything will publish it, and that
-- is the point of the column rather than a looseness in it. Which name
-- a network *answers* with is decided when a name is read -- an
-- operator's record first, then a binding, then the lease that got
-- there first -- so a client that asked for a name another holder
-- already has still has what it asked for recorded, and gets the name
-- if the holder ahead of it goes away. Deciding it here instead would
-- mean a binding configured after a lease took a name could not take
-- the name back without something sweeping the table.
--
-- It is on the lease rather than on the client, because the lease is
-- the only row there is: a client is not a resource in this schema, a
-- lease is keyed by `(network, address)`, and a client that moves to a
-- second address names itself again on the way.
ALTER TABLE lease
    ADD COLUMN hostname TEXT
    CHECK (hostname IS NULL OR (length(hostname) BETWEEN 1 AND 63));

-- And both values into the events already recorded, which makes this
-- the third migration in this set that rewrites something the store
-- has already said happened.
--
-- The reasoning is `0009_lease_time.sql`'s and it does not generalise
-- beyond this case. An event carries a resource's whole post-state and
-- a consumer applies it as a complete description, refusing a state it
-- cannot parse rather than filling in what is missing -- deliberately,
-- because a key one build writes and another drops is how two
-- descriptions of one resource come to disagree. So a network or a
-- lease event written before these columns existed stops being
-- readable the moment they exist, and a consumer resuming a watch
-- across the upgrade is stopped by events describing a past the store
-- can no longer explain, until they age out of the retained window.
--
-- What makes the rewrite honest rather than merely convenient is that
-- both values are retroactively true. No network accepted a client's
-- name before the column above existed and no lease carried one, so
-- `false` and absent are what each of them held at every position
-- already in the log, and writing that into those states records what
-- was true rather than inventing it. The same statement for a value
-- somebody had to choose would be a migration deciding what an
-- operator did in the past, which is a thing no migration here may do.
--
-- Each state is rebuilt rather than added to, because a key has to
-- land where the writer puts it: `json_insert` appends to the end of
-- an object, and a resource's snapshot is compared against the event
-- of the same write as text, so a key in the wrong position reads as
-- two spellings of one resource. A row with no state is a deletion --
-- that being the post-state of something removed -- and is left alone.
--
-- `json(...)` around the boolean is what makes it a JSON `false`
-- rather than the integer the column holds. The two are the same fact
-- and not the same value: a consumer parses this state into a typed
-- structure, and a 0 where it expects a boolean is an event it refuses
-- -- which is the failure this backfill exists to prevent, arriving by
-- the back door.
UPDATE event_log
   SET state = json_object('name', json_extract(state, '$.name'),
                           'lease_seconds', json_extract(state, '$.lease_seconds'),
                           'accept_client_names', json('false'),
                           'written_by', json_extract(state, '$.written_by'))
 WHERE kind = 'network' AND state IS NOT NULL;

UPDATE event_log
   SET state = json_object('network', json_extract(state, '$.network'),
                           'address', json_extract(state, '$.address'),
                           'holder_kind', json_extract(state, '$.holder_kind'),
                           'holder_value', json_extract(state, '$.holder_value'),
                           'lease_id', json_extract(state, '$.lease_id'),
                           'acquired_at', json_extract(state, '$.acquired_at'),
                           'expires_at', json_extract(state, '$.expires_at'),
                           'hostname', NULL,
                           'written_by', json_extract(state, '$.written_by'))
 WHERE kind = 'lease' AND state IS NOT NULL;
