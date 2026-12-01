-- The names inside a network's own zones that are sent to a resolver
-- instead of being answered.
--
-- Applied to a database that already carries every resource, the
-- tokens, the actor columns, the network's lease time, its zones, the
-- name a client asks to be called, the reverse index, the option
-- values and the widened record types. As with every migration here,
-- this file is never edited once it has been released: a change to the
-- shape of this table is a new file beside it, because an edit here
-- describes a database that only a fresh install has ever had.
--
-- One table, STRICT like every other in this schema, and a child of
-- `network` with `ON DELETE RESTRICT`: a network that sends one of its
-- own names upstream refuses to be deleted rather than quietly
-- dropping the exception, and the refusal names what is in the way. A
-- row discarded with its network would be a name that went back to
-- being answered out of the zone -- which for the name this table
-- exists for is a certificate renewal that cannot see its own
-- challenge record, and nothing anywhere saying why.

-- A forwarded name: a name under a network, and a resolver to send it
-- to.
--
-- This is a table of its own and not a nullable `name` column on
-- `upstream_resolver`, although the configuration grammar this
-- replaces spells both with one directive. The two are different
-- facts. An upstream resolver is where a network sends everything it
-- is *not* authoritative for; a row here is a named exception that
-- beats a zone's authority, inside a name space the daemon would
-- otherwise answer out of its own data. Folding them together would
-- make "the resolvers this network forwards to" a query with an
-- `IS NULL` in it, which is how a default becomes a special case of an
-- exception -- and the key's own component would be the nullable one.
--
-- The primary key is `(network, name, address)`, the whole of the
-- resource's identity, with the network leading it as every key in
-- this schema does. Several rows for one name are several resolvers
-- for that name, which is the same shape `upstream_resolver` has and
-- is why the address is in the key rather than beside it: there is
-- nothing about one of these to change, so a row whose address moved
-- is a different row. The same name in two networks is the ordinary
-- case rather than a conflict -- two networks may publish the same
-- suffix, which is most of what makes them two networks -- so the name
-- is not an identity on its own and there is no table in which it is.
--
-- `name` is a whole owner name rather than a label, in the canonical
-- form every name in this schema is held in: lower case, without the
-- root's trailing dot. It takes a record's grammar rather than a host
-- name's, because `_acme-challenge.<zone>` is exactly the shape this
-- table exists for and an underscore is a name's business rather than
-- a host name's (RFC 2181 section 11).
--
-- A row covers the name and every name beneath it at label
-- boundaries, longest match winning, and that rule is the front-end's
-- rather than this column's: the match is on the way out, and nothing
-- here could express it. Two things follow that are worth stating
-- because an operator reading this table will assume otherwise.
-- `x.<name>` is covered and a name that merely ends in the same text
-- is not, the boundary being a label and not a substring. And
-- `_acme-challenge.<host>.<zone>` is **not** beneath
-- `_acme-challenge.<zone>` -- it is the same first label under a
-- different parent -- so a per-host challenge name needs a row of its
-- own, and no matcher anywhere can make one row cover both.
--
-- The address is one INTEGER holding its 32-bit value, with the same
-- two CHECK constraints every other address column in this schema
-- carries. There is no port column, for the reason
-- `0010_zones.sql` gives above `upstream_resolver`: a resolver is
-- reached on port 53, and a column for the one deployment that needs
-- otherwise is a column with no consumer. There is no ordering column
-- either, and no preference between the resolvers of one name: the
-- rows of a name are read in address order, which the key already
-- gives for nothing, and a preference is a policy nobody has asked
-- for.
--
-- What the write path refuses, because the column cannot: a name that
-- falls inside none of the network's zones, and a name that *is* one
-- of them. The first is refused because this table's job is to carve
-- an exception out of a zone's authority, and which resolver a name
-- outside every zone goes to is a different question that
-- `upstream_resolver` does not answer per name and is not extended to
-- here. (The reference implementation was measured accepting such a
-- row and honouring it, so the refusal is a narrowing rather than a
-- row that would have done nothing.) The second is refused because a
-- row at a zone's apex is not an exception at all: it would cover the
-- whole zone, leaving every record an operator configured in it
-- unanswerable with nothing saying so. A zone whose every name should
-- go upstream is a zone that should not be configured.
CREATE TABLE forward_name (
    network TEXT NOT NULL REFERENCES network(name) ON DELETE RESTRICT,
    name TEXT NOT NULL,
    address INTEGER NOT NULL,
    cursor_seq INTEGER NOT NULL,
    written_by TEXT NOT NULL,
    PRIMARY KEY (network, name, address),
    CHECK (address >= 0),
    CHECK (address <= 4294967295)
) STRICT;

-- No index beside the primary key. The only question asked of this
-- table is "every name this network forwards", which the key's
-- leading column answers in the order the key holds them -- and that
-- is the question the DNS front-end asks once, when it builds a
-- network's catalog, because which handler a name reaches is routing
-- and routing cannot be read after the routing. An index on the name
-- alone would answer which networks forward a given name, which
-- nothing should be asking and which is the shape of lookup
-- `0010_zones.sql` warns about above its own tables: one that can be
-- answered without naming a network is the one that serves a network
-- its neighbour's configuration.
