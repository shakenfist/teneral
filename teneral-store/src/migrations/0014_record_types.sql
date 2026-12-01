-- The record types a zone can publish, widened from the address record
-- alone to the alias and the text record beside it.
--
-- Applied to a database that already carries every resource, the
-- tokens, the actor columns, the network's lease time, its zones, the
-- name a client asks to be called, the reverse index and the DHCPv4
-- option values. As with every migration here, this file is never
-- edited once it has been released: a change to the shape of this
-- table is a new file beside it, because an edit here describes a
-- database that only a fresh install has ever had.
--
-- The whole of this file is one table rebuilt, and it is written out
-- rather than expressed because SQLite has no way to express it.
-- `ALTER TABLE` can rename a table, rename a column, add a column and
-- drop a column; it cannot alter a CHECK constraint, which is part of
-- the table's declaration rather than of its data. The only way to
-- widen one is therefore the twelve-step procedure the SQLite
-- documentation sets out for "making other kinds of table schema
-- changes": create the table in its new shape under another name, copy
-- every row across, drop the old table, rename the new one into its
-- place, and rebuild the indexes the drop took with it.
--
-- Forward-only, like every migration here. There is no down-migration
-- and the copy is the whole of the data movement: a database that has
-- applied this file holds exactly the rows it held before, under a
-- declaration that accepts two more values in one column. Nothing is
-- rewritten, because nothing about an existing row changes -- an
-- address record's type is still `a` and its rdata is still the dotted
-- quad.
--
-- The migration runs inside the transaction the applier opens, so a
-- failure anywhere in it leaves the original table in place with its
-- original rows. That matters more here than in a file that only
-- creates something: between the `DROP` and the `RENAME` there is a
-- moment at which no table called `static_record` exists, and it is
-- the transaction that makes that moment unobservable.
--
-- That transaction is also why step two of the documented procedure
-- is missing. It asks for `PRAGMA foreign_keys=OFF`, which SQLite
-- ignores inside a transaction, so this rebuild runs with foreign
-- keys on. It is sound here because `static_record` is a child of
-- `network` and no table references `static_record`: there is no
-- REFERENCES clause for the `RENAME` to rewrite and no action for the
-- `DROP` to fire. A later file rebuilding a table that other tables
-- do reference cannot assume the same, and cannot turn the pragma off
-- from inside the applier either -- which is the thing to know before
-- copying the shape of this file.

-- The table in its new shape, under a name nothing else uses. Every
-- column, every constraint and the primary key are copied from
-- `0010_zones.sql` unchanged -- that file's comments are still the
-- explanation of why the key holds the record's data and why `rdata`
-- is TEXT, and they are deliberately not restated here, because two
-- copies of one argument are two things to keep in step. What is new
-- is the one list in the CHECK.
--
-- `type` is constrained to the types the front-end knows how to
-- answer, which is now three. The CHECK duplicates a list that also
-- exists in the code, exactly as `selector_kind` does in
-- `0003_bindings.sql` and `code` does in `0013_dhcp_options.sql`, and
-- for the same reason: a type the front-end cannot serve would be a
-- record an operator configured, that the store stored, and that no
-- query would ever be answered from -- a configured answer that is
-- silently never given. The two lists are held together by a test that
-- writes every type the code knows through the engine directly and
-- asserts the table takes them all.
--
-- The three are the ones a consumer has asked for. `a` is one IPv4
-- address for a name (RFC 1035 section 3.4.1). `cname` is the
-- canonical name a name is an alias for (section 3.3.1), whose rdata
-- is a domain name held in the same canonical lower case, without the
-- root's trailing dot, that every other name in this schema is held
-- in. `txt` is one or more character-strings (section 3.3.14), whose
-- rdata is the presentation form of the lot -- each string quoted,
-- separated by one space -- because a record's rdata is a component of
-- this key and one list of strings must therefore have exactly one
-- spelling. What keeps that equality sound is the same thing that
-- keeps an address record's sound: the layer above parses the value
-- according to its type and writes back the one rendering of it.
--
-- `aaaa`, `srv` and `mx` are still absent, and absent for the reason
-- the list is a list: nothing answers them yet.
CREATE TABLE static_record_new (
    network TEXT NOT NULL REFERENCES network(name) ON DELETE RESTRICT,
    name TEXT NOT NULL,
    type TEXT NOT NULL,
    rdata TEXT NOT NULL,
    cursor_seq INTEGER NOT NULL,
    written_by TEXT NOT NULL,
    PRIMARY KEY (network, name, type, rdata),
    CHECK (type IN ('a', 'cname', 'txt'))
) STRICT;

-- Every row, with its columns named rather than taken positionally: a
-- copy written `SELECT *` would silently reorder if the two
-- declarations ever came apart, and the whole point of this file is
-- that they have.
INSERT INTO static_record_new
    (network, name, type, rdata, cursor_seq, written_by)
SELECT network, name, type, rdata, cursor_seq, written_by
  FROM static_record;

-- The old table goes, and takes its index with it: SQLite drops the
-- indexes of a dropped table, which is why the index is recreated
-- below rather than left alone.
DROP TABLE static_record;

ALTER TABLE static_record_new RENAME TO static_record;

-- The reverse index, rebuilt exactly as `0010_zones.sql` declared it.
-- Its comments there are the explanation -- why the network leads it,
-- why it is not an index on `(type, rdata)` alone, and why it is
-- deliberately not unique -- and they still hold of this copy.
--
-- The widened type column changes nothing about it. A PTR query asks
-- for the names holding an address, which is `type = 'a'` and a
-- dotted quad; an alias and a text record are rows this index covers
-- and that nothing looks for through it, which costs the width of
-- their own entries and no correctness.
CREATE INDEX static_record_by_rdata ON static_record (network, type, rdata);
