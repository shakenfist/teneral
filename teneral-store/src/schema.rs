//! The schema, and the forward-only migrations that reach it.
//!
//! The version a database is at lives in `PRAGMA user_version`, which
//! is a field in the file's own header. That is deliberate: it costs
//! no table, it is written in the same transaction as the statements
//! it describes, and a database that half-applied a migration is
//! therefore impossible rather than merely unlikely.
//!
//! Migrations only go forward. A database at a version this build
//! does not know is refused rather than interpreted, and there is no
//! downgrade path at all; the reasoning for both is on
//! [`Error::SchemaAhead`](crate::Error::SchemaAhead).

use std::path::Path;

use rusqlite::Connection;

use crate::error::{Error, Result};

/// The schema version this build understands.
///
/// A database at a lower version is migrated up to it on open; one
/// above it is refused. Adding a migration raises this, in the same
/// commit, and the test at the foot of this file is what notices if
/// only one of the two happened.
pub const SCHEMA_VERSION: u32 = 15;

/// One step from the version below it to its own.
struct Migration {
    /// The version the database is at once this has been applied.
    version: u32,
    /// The statements that take it there.
    sql: &'static str,
}

/// Every migration, in the order they apply.
///
/// The SQL lives in its own files rather than in string literals
/// here. It is the part of this crate a reviewer reads most closely,
/// and a `.sql` file is the form in which an identity or a constraint
/// can be read without a Rust compiler in the way.
const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: include_str!("migrations/0001_foundations.sql"),
    },
    Migration {
        version: 2,
        sql: include_str!("migrations/0002_resources.sql"),
    },
    Migration {
        version: 3,
        sql: include_str!("migrations/0003_bindings.sql"),
    },
    Migration {
        version: 4,
        sql: include_str!("migrations/0004_leases.sql"),
    },
    Migration {
        version: 5,
        sql: include_str!("migrations/0005_history.sql"),
    },
    Migration {
        version: 6,
        sql: include_str!("migrations/0006_tokens.sql"),
    },
    Migration {
        version: 7,
        sql: include_str!("migrations/0007_epoch_attribution.sql"),
    },
    Migration {
        version: 8,
        sql: include_str!("migrations/0008_event_state_attribution.sql"),
    },
    Migration {
        version: 9,
        sql: include_str!("migrations/0009_lease_time.sql"),
    },
    Migration {
        version: 10,
        sql: include_str!("migrations/0010_zones.sql"),
    },
    Migration {
        version: 11,
        sql: include_str!("migrations/0011_client_names.sql"),
    },
    Migration {
        version: 12,
        sql: include_str!("migrations/0012_reverse_names.sql"),
    },
    Migration {
        version: 13,
        sql: include_str!("migrations/0013_dhcp_options.sql"),
    },
    Migration {
        version: 14,
        sql: include_str!("migrations/0014_record_types.sql"),
    },
    Migration {
        version: 15,
        sql: include_str!("migrations/0015_forward_names.sql"),
    },
];

/// Bring a database up to [`SCHEMA_VERSION`], or refuse it.
///
/// `path` is carried only so that a refusal can name the file: an
/// operator reading the message needs to know which database was
/// ahead, and by then the connection is no use for telling them.
pub(crate) fn migrate(conn: &mut Connection, path: &Path) -> Result<()> {
    let found = user_version(conn)?;

    if found > SCHEMA_VERSION {
        return Err(Error::schema_ahead(path, found, SCHEMA_VERSION));
    }

    for migration in MIGRATIONS.iter().filter(|m| m.version > found) {
        let transaction = conn
            .transaction()
            .map_err(|e| Error::storage(format!("starting migration {}", migration.version), e))?;

        transaction
            .execute_batch(migration.sql)
            .map_err(|e| Error::storage(format!("applying migration {}", migration.version), e))?;

        // The version has to move in the same transaction as the
        // statements it describes, or a crash between the two leaves
        // a database whose header disagrees with its own tables. It
        // cannot be a bound parameter -- no pragma can -- but the
        // value is a constant from the table above and never reaches
        // here from outside.
        transaction
            .execute_batch(&format!("PRAGMA user_version = {};", migration.version))
            .map_err(|e| {
                Error::storage(
                    format!("recording migration {} as applied", migration.version),
                    e,
                )
            })?;

        transaction.commit().map_err(|e| {
            Error::storage(format!("committing migration {}", migration.version), e)
        })?;
    }

    // Read the version back rather than assuming the loop above left
    // it right. The cost is one pragma per open, and what it catches
    // is a migration that applied its statements and failed to record
    // itself -- which would otherwise be invisible until the next
    // open applied it a second time.
    let reached = user_version(conn)?;
    if reached != SCHEMA_VERSION {
        return Err(Error::Malformed {
            detail: format!(
                "its schema version is {reached} after migrating, not the {SCHEMA_VERSION} \
                 the migrations should have left it at"
            ),
        });
    }

    Ok(())
}

/// The version written in the database's header.
pub(crate) fn user_version(conn: &Connection) -> Result<u32> {
    let found: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| Error::storage("reading the database's schema version", e))?;

    // The pragma is a signed 32-bit field, so the type system allows
    // values no migration here could have written. A negative one
    // means something else has been using this file, which is worth
    // saying rather than clamping.
    u32::try_from(found).map_err(|_| Error::Malformed {
        detail: format!("its schema version is {found}, which no teneral ever wrote"),
    })
}

#[cfg(test)]
mod tests {
    use super::{MIGRATIONS, SCHEMA_VERSION};
    use crate::db::Database;
    use crate::error::Error;
    use crate::test_support::TempStore;
    use rusqlite::Connection;

    #[test]
    fn migrations_are_contiguous_and_reach_the_declared_version() {
        // A migration added without raising SCHEMA_VERSION leaves a
        // store that migrates itself on every open and never records
        // it; raising the version without the migration leaves one
        // that claims a schema it does not have. Both are one-line
        // mistakes, and this is the only thing that would notice.
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            let expected = u32::try_from(index).unwrap() + 1;
            assert_eq!(
                migration.version, expected,
                "migrations must be numbered from 1 with no gaps"
            );
        }

        let last = MIGRATIONS.last().unwrap();
        assert_eq!(last.version, SCHEMA_VERSION);
    }

    #[test]
    fn a_fresh_database_is_migrated_to_the_declared_version() {
        let store = TempStore::new("fresh");
        let database = Database::open(store.path()).unwrap();

        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn reopening_a_migrated_database_applies_nothing() {
        let store = TempStore::new("reopen");

        let epoch = {
            let database = Database::open(store.path()).unwrap();
            database.epoch().clone()
        };

        // The migration generates the epoch, so an epoch that
        // survived the reopen is proof that the migration was not run
        // a second time -- a stronger statement than the version
        // being unchanged, which an idempotent migration would also
        // satisfy.
        let database = Database::open(store.path()).unwrap();
        assert_eq!(database.epoch(), &epoch);
        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn a_populated_database_from_the_version_below_keeps_its_identity_row() {
        // The upgrade path, built the only way it can be: every
        // migration but the last applied with the engine, which is
        // the database a build before this one would have left, and
        // then opened through the code that carries the last one.
        let store = TempStore::new("upgrade");
        let previous = SCHEMA_VERSION - 1;

        let epoch = {
            let connection = Connection::open(store.path()).unwrap();
            connection
                .execute_batch("PRAGMA foreign_keys = ON;")
                .unwrap();

            for migration in MIGRATIONS.iter().filter(|m| m.version <= previous) {
                connection.execute_batch(migration.sql).unwrap();
            }
            connection
                .execute_batch(&format!("PRAGMA user_version = {previous};"))
                .unwrap();

            // Populated, and with two networks using the same
            // addresses, because what has to survive a migration is a
            // database in use rather than a fresh one: a migration
            // that rebuilt a table would take these with it.
            //
            // The events carry the keys a build at the previous
            // version wrote, which is what makes this a database in
            // use rather than one assembled for the test. A build that
            // knew about the network's lease time, the switch for the
            // name a client asks to be called, and the name itself put
            // all three in the states it composed, so these rows do
            // too -- and the deletion's state is its absence.
            connection
                .execute_batch(
                    "INSERT INTO network (name, cursor_seq) VALUES ('alpha', 0), ('beta', 0);
                     INSERT INTO address_range
                         (network, name, first_address, last_address, cursor_seq)
                     VALUES ('alpha', 'pool', 167772170, 167772260, 0),
                            ('beta', 'pool', 167772170, 167772260, 0);
                     INSERT INTO lease
                         (network, address, holder_kind, holder_value, lease_id,
                          acquired_at, expires_at, cursor_seq, written_by)
                     VALUES ('alpha', 167772170, 'mac', 'aa:bb:cc:dd:ee:ff', 0,
                             1700000000, 1700043200, 0, 'peer:0');
                     INSERT INTO event_log
                         (network, kind, resource_id, state, recorded_at, actor)
                     VALUES ('alpha', 'network', 'alpha',
                             json_object('name', 'alpha', 'lease_seconds', 43200,
                                         'accept_client_names', json('false'),
                                         'written_by', 'peer:0'),
                             1700000000, 'peer:0'),
                            ('alpha', 'lease', '10.0.0.10',
                             json_object('network', 'alpha', 'address', 167772170,
                                         'holder_kind', 'mac',
                                         'holder_value', 'aa:bb:cc:dd:ee:ff',
                                         'lease_id', 0, 'acquired_at', 1700000000,
                                         'expires_at', 1700043200,
                                         'hostname', NULL,
                                         'written_by', 'peer:0'),
                             1700000000, 'peer:0'),
                            ('alpha', 'network', 'alpha', NULL, 1700000001, 'peer:0');",
                )
                .unwrap();

            connection
                .query_row("SELECT epoch FROM store_identity WHERE id = 1", [], |row| {
                    row.get::<_, String>(0)
                })
                .unwrap()
        };

        let database = Database::open(store.path()).unwrap();
        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(database.epoch().as_str(), epoch, "the epoch is the file's");

        // The row was written before the store recorded who replaces
        // an epoch, so what it says is that nobody has -- not that
        // somebody did at the instant of the migration.
        let connection = Connection::open(store.path()).unwrap();
        let (minted_by, minted_at): (String, Option<i64>) = connection
            .query_row(
                "SELECT minted_by, minted_at FROM store_identity WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(minted_by, "unrecorded");
        assert_eq!(minted_at, None);

        // And both networks are still there, with their ranges.
        let networks: i64 = connection
            .query_row("SELECT count(*) FROM network", [], |row| row.get(0))
            .unwrap();
        let ranges: i64 = connection
            .query_row("SELECT count(*) FROM address_range", [], |row| row.get(0))
            .unwrap();
        assert_eq!((networks, ranges), (2, 2));

        // And each of them can answer how long it holds an address
        // for, although no operator ever set it. A network with no
        // lease time would be a network the front-end cannot answer a
        // client from at all, so the migration's default is what makes
        // an older database complete rather than merely readable.
        let lease_seconds: Vec<i64> = connection
            .prepare("SELECT lease_seconds FROM network ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(lease_seconds, vec![43_200, 43_200]);

        // And neither of them accepts the name a client asks to be
        // called, which is what a database written before the switch
        // existed honestly reads as: nothing accepted one, because
        // there was nothing to accept it with. A migration that
        // turned it on would be a migration opening a network's name
        // space to whoever is on the link, for every network that
        // already existed, without an operator asking.
        let accepting: Vec<i64> = connection
            .prepare("SELECT accept_client_names FROM network ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(accepting, vec![0, 0]);

        // And the lease that was already held carries no client name,
        // the client that took it never having been able to ask for
        // one.
        let hostname: Option<String> = connection
            .query_row("SELECT hostname FROM lease", [], |row| row.get(0))
            .unwrap();
        assert_eq!(hostname, None);

        // And each of them publishes no names, configures no option
        // values and forwards none of its own names, which is what a
        // database written before any of those existed honestly reads
        // as: the tables are there, so a read of them answers rather
        // than failing, and an operator who wants a zone, an option or
        // an exception writes one. A migration that invented a zone for
        // an existing network would be a migration publishing a name
        // space nobody asked for; one that invented an option value
        // would be answering clients with a router or a resolver nobody
        // configured, while the derived answer those two codes already
        // had is the right one wherever the gateway is the server; and
        // one that invented a forwarded name would be sending a name
        // out of a network that had been told it was authoritative for
        // it.
        for table in [
            "zone",
            "static_record",
            "upstream_resolver",
            "dhcp_option",
            "forward_name",
        ] {
            let rows: i64 = connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap_or_else(|error| panic!("reading {table}: {error}"));
            assert_eq!(rows, 0, "{table}");
        }

        // And the events already in the log still say what they said.
        // A consumer applies an event as a resource's whole state and
        // the layer above refuses one whose keys are not the keys this
        // build writes, so an event the upgrade had touched -- or one
        // whose keys the upgrade should have touched and did not --
        // would stop a watch resuming across it. Compared as text,
        // because that is how a snapshot and an event of one write are
        // compared, and a key has to sit where the writer puts it
        // rather than merely be present. The last migration that
        // rewrote these states is five versions back now, and this
        // version rewrites a *table* rather than anything in the log
        // -- so what these two assertions say is that the states came
        // through the upgrade exactly as they were written. The test
        // below starts from before the rewrites and is about those,
        // and the one after it is about the table rebuild.
        let states: Vec<Option<String>> = connection
            .prepare("SELECT state FROM event_log WHERE kind = 'network' ORDER BY seq")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            states,
            vec![
                Some(
                    r#"{"name":"alpha","lease_seconds":43200,"accept_client_names":false,"written_by":"peer:0"}"#
                        .to_owned()
                ),
                // A deletion's state is its absence, and a backfill
                // that gave it one would be a resource that came back.
                None,
            ]
        );

        // And the lease event still carries the name key, as a null
        // rather than as an absence: a consumer applies a state as a
        // resource's whole description and refuses one whose keys are
        // not the keys this build writes, so a key missing here is a
        // watch that cannot resume across the upgrade. Null is also
        // what was true -- the lease was taken by a client that had
        // not asked for a name.
        let lease_state: Option<String> = connection
            .query_row(
                "SELECT state FROM event_log WHERE kind = 'lease'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            lease_state.as_deref(),
            Some(
                r#"{"network":"alpha","address":167772170,"holder_kind":"mac","holder_value":"aa:bb:cc:dd:ee:ff","lease_id":0,"acquired_at":1700000000,"expires_at":1700043200,"hostname":null,"written_by":"peer:0"}"#
            )
        );
    }

    #[test]
    fn the_records_a_table_rebuild_found_are_the_records_it_left() {
        // The one migration here that rebuilds a table rather than
        // adding one, because SQLite cannot alter a CHECK. A rebuild
        // is the step where rows go missing, come back with the wrong
        // bookkeeping, or lose the index that was dropped with the
        // table, and none of those would fail any other test: the
        // widened column would work perfectly for records written
        // afterwards.
        //
        // Two networks holding the same name at different addresses,
        // which is this suite's standing shape and the one where a
        // rebuild that joined the rows wrongly would be visible.
        let store = TempStore::new("record-types");
        // The version before the rebuild, pinned rather than relative
        // to the declared one. `SCHEMA_VERSION - 1` was right while
        // the rebuild was the last migration, and the next migration
        // after it would have quietly made this test apply the rebuild
        // itself with the engine and then assert that opening the
        // database changed nothing -- a test that passes without
        // exercising what it is named for.
        let previous = 13;

        {
            let connection = Connection::open(store.path()).unwrap();
            connection
                .execute_batch("PRAGMA foreign_keys = ON;")
                .unwrap();

            for migration in MIGRATIONS.iter().filter(|m| m.version <= previous) {
                connection.execute_batch(migration.sql).unwrap();
            }
            connection
                .execute_batch(&format!("PRAGMA user_version = {previous};"))
                .unwrap();

            connection
                .execute_batch(
                    "INSERT INTO network (name, cursor_seq) VALUES ('alpha', 0), ('beta', 0);
                     INSERT INTO zone (network, suffix, ttl_seconds, cursor_seq, written_by)
                     VALUES ('alpha', 'lan', 600, 0, 'peer:0'),
                            ('beta', 'lan', 600, 0, 'peer:0');
                     INSERT INTO static_record
                         (network, name, type, rdata, cursor_seq, written_by)
                     VALUES ('alpha', 'printer.lan', 'a', '10.0.0.5', 3, 'peer:1000'),
                            ('alpha', 'printer.lan', 'a', '10.0.0.6', 4, 'peer:1000'),
                            ('beta', 'printer.lan', 'a', '10.0.0.7', 5, 'peer:1001');",
                )
                .unwrap();
        }

        let database = Database::open(store.path()).unwrap();
        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);

        let connection = Connection::open(store.path()).unwrap();

        // Every row, with its bookkeeping: the position it was written
        // at and who wrote it are columns a copy could silently drop
        // or shift, and a record whose cursor moved would move its
        // zone's serial with it.
        let rows: Vec<(String, String, String, i64, String)> = connection
            .prepare(
                "SELECT network, name, rdata, cursor_seq, written_by FROM static_record
                 ORDER BY network, rdata",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    "alpha".to_owned(),
                    "printer.lan".to_owned(),
                    "10.0.0.5".to_owned(),
                    3,
                    "peer:1000".to_owned()
                ),
                (
                    "alpha".to_owned(),
                    "printer.lan".to_owned(),
                    "10.0.0.6".to_owned(),
                    4,
                    "peer:1000".to_owned()
                ),
                (
                    "beta".to_owned(),
                    "printer.lan".to_owned(),
                    "10.0.0.7".to_owned(),
                    5,
                    "peer:1001".to_owned()
                ),
            ]
        );

        // The index the drop took with it is back. Named rather than
        // counted, because a reverse query that fell back to a scan
        // would answer correctly and only slowly -- which is exactly
        // the kind of regression no other test would notice.
        let index: Option<String> = connection
            .query_row(
                "SELECT name FROM sqlite_master
                 WHERE type = 'index' AND tbl_name = 'static_record' AND name = ?1",
                ["static_record_by_rdata"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index.as_deref(), Some("static_record_by_rdata"));

        // The widened constraint is the point of the rebuild, and the
        // narrowing it kept is the other half: three types in and a
        // fourth refused.
        for (kind, rdata) in [("cname", "host.lan"), ("txt", "\"hello\"")] {
            connection
                .execute(
                    "INSERT INTO static_record
                         (network, name, type, rdata, cursor_seq, written_by)
                     VALUES ('alpha', 'www.lan', ?1, ?2, 6, 'peer:1000')",
                    rusqlite::params![kind, rdata],
                )
                .unwrap_or_else(|error| panic!("the rebuilt table refused {kind}: {error}"));
        }
        assert!(
            connection
                .execute(
                    "INSERT INTO static_record
                         (network, name, type, rdata, cursor_seq, written_by)
                     VALUES ('alpha', 'www.lan', 'aaaa', '::1', 7, 'peer:1000')",
                    [],
                )
                .is_err(),
            "the rebuilt table accepted a type nothing answers"
        );

        // And the child relationship survived: a network whose records
        // are configured still refuses to be deleted, rather than
        // taking a name space with it.
        assert!(
            connection
                .execute("DELETE FROM network WHERE name = 'alpha'", [])
                .is_err(),
            "the rebuilt table lost its foreign key"
        );
    }

    /// One row in every table that carries a foreign key, with the
    /// parents they need.
    ///
    /// Hand written rather than driven through the store's own writes,
    /// because what is under test is the schema the migrations leave
    /// and not the operations: a row inserted with SQL reaches the
    /// table whatever the code above it believes about it.
    const ONE_ROW_EACH: &str = "
        INSERT INTO network (name, cursor_seq) VALUES ('alpha', 1);
        INSERT INTO token (id, name, secret_sha256, all_networks, minted_by, minted_at)
        VALUES ('token', 'a token', 'sha', 1, 'operator', 1700000000);

        INSERT INTO attachment (namespace, ifname, network, cursor_seq)
        VALUES ('default', 'eth0', 'alpha', 2);
        INSERT INTO address_range (network, name, first_address, last_address, cursor_seq)
        VALUES ('alpha', 'pool', 167772160, 167772170, 3);
        INSERT INTO binding
            (network, selector_kind, selector_value, address, hostname, cursor_seq)
        VALUES ('alpha', 'mac', 'aa:bb:cc:dd:ee:ff', 167772161, 'kettle', 4);
        INSERT INTO lease
            (network, address, holder_kind, holder_value, lease_id, acquired_at,
             expires_at, cursor_seq)
        VALUES ('alpha', 167772162, 'mac', 'aa:bb:cc:dd:ee:00', 1, 1700000000, 1700043200, 5);
        INSERT INTO zone (network, suffix, ttl_seconds, cursor_seq, written_by)
        VALUES ('alpha', 'lan', 600, 6, 'peer:0');
        INSERT INTO static_record (network, name, type, rdata, cursor_seq, written_by)
        VALUES ('alpha', 'printer.lan', 'a', '10.0.0.5', 7, 'peer:0');
        INSERT INTO upstream_resolver (network, address, cursor_seq, written_by)
        VALUES ('alpha', 134744072, 8, 'peer:0');
        INSERT INTO dhcp_option (network, code, value, cursor_seq, written_by)
        VALUES ('alpha', 6, '10.0.0.1', 9, 'peer:0');
        INSERT INTO forward_name (network, name, address, cursor_seq, written_by)
        VALUES ('alpha', 'printer.lan', 134744072, 10, 'peer:0');
        INSERT INTO token_network (token, network) VALUES ('token', 'alpha');
        INSERT INTO token_capability (token, capability) VALUES ('token', 'read');
    ";

    #[test]
    fn every_foreign_key_the_chain_leaves_points_at_the_table_it_names() {
        // The guard for the hazard 0014's comment warns about, which
        // nothing else here would catch. SQLite cannot drop a CHECK,
        // so a migration that changes one rebuilds the table, and
        // step two of the documented procedure -- `PRAGMA
        // foreign_keys=OFF` -- is one the applier cannot take: the
        // pragma is a no-op inside a transaction. With enforcement
        // left on, `ALTER TABLE ... RENAME` rewrites the REFERENCES
        // clauses that name the table being renamed, in every other
        // table, to name its new name. A rebuild that renames the old
        // table out of the way therefore leaves every child of it
        // referencing a table that is about to be dropped, and
        // nothing says so: the schema is wrong and every existing
        // test still passes, because the tables are correct for as
        // long as nobody writes to them.
        //
        // Which is why this populates rather than only checks. A
        // child table with no rows is reported clean by
        // `foreign_key_check` even when its parent does not exist, so
        // an empty database would assert nothing. With a row in each,
        // the two shapes the mistake takes are both caught: a
        // reference to a table that is gone fails the insert itself,
        // and a reference to one that exists and is wrong -- a `_new`
        // table left in place -- fails the check.
        //
        // The list of tables is read out of the schema and asserted
        // non-empty row by row, so that a table added with a foreign
        // key and not added to `ONE_ROW_EACH` fails here rather than
        // being a table this guard silently stops covering.
        let store = TempStore::new("foreign-keys");
        let database = Database::open(store.path()).unwrap();
        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
        drop(database);

        let connection = Connection::open(store.path()).unwrap();
        connection
            .execute_batch("PRAGMA foreign_keys = ON;")
            .unwrap();
        connection.execute_batch(ONE_ROW_EACH).unwrap();

        // Table and parent, which is the pair that names the mistake.
        // The row id between them is not read: a table without one
        // reports it as null.
        let mut statement = connection.prepare("PRAGMA foreign_key_check").unwrap();
        let violations: Vec<(String, String)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            violations.is_empty(),
            "a foreign key does not point at the table it names: {violations:?}"
        );
        drop(statement);

        let mut statement = connection
            .prepare(
                "SELECT name FROM sqlite_master
                  WHERE type = 'table'
                    AND EXISTS (SELECT 1 FROM pragma_foreign_key_list(name))
                  ORDER BY name",
            )
            .unwrap();
        let children: Vec<String> = statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        drop(statement);

        assert!(
            !children.is_empty(),
            "no table carries a foreign key, so the check above asserted nothing"
        );
        for table in &children {
            let rows: i64 = connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert!(
                rows > 0,
                "{table} carries a foreign key and holds no row, so the check above says \
                 nothing about it -- give it one in ONE_ROW_EACH"
            );
        }
    }

    #[test]
    fn a_database_from_before_a_home_lan_opens_with_both_of_its_tables_empty() {
        // Twelve is the schema a build before any of this work would
        // have left: zones and records and reverse names, and nothing
        // about a DHCP option value or a name sent upstream from
        // inside a zone. What has to be true of such a database is
        // that it opens, that the two tables added since answer a
        // read rather than failing one, and that nothing in it had to
        // be written by an operator to get there -- a daemon upgraded
        // in place serves exactly what it served before.
        //
        // Pinned to twelve rather than written relative to the
        // declared version, because that is the claim: this is the
        // database a release made, and it stays the one worth opening
        // however many migrations land afterwards.
        let store = TempStore::new("before-a-home-lan");
        let before = 12;

        {
            let connection = Connection::open(store.path()).unwrap();
            connection
                .execute_batch("PRAGMA foreign_keys = ON;")
                .unwrap();

            for migration in MIGRATIONS.iter().filter(|m| m.version <= before) {
                connection.execute_batch(migration.sql).unwrap();
            }
            connection
                .execute_batch(&format!("PRAGMA user_version = {before};"))
                .unwrap();

            // Two networks publishing the same name at different
            // addresses, which is this suite's standing shape: the
            // rebuild between then and now runs over these rows.
            connection
                .execute_batch(
                    "INSERT INTO network (name, cursor_seq) VALUES ('alpha', 0), ('beta', 0);
                     INSERT INTO zone (network, suffix, ttl_seconds, cursor_seq, written_by)
                     VALUES ('alpha', 'lan', 600, 1, 'peer:0'),
                            ('beta', 'lan', 600, 2, 'peer:0');
                     INSERT INTO static_record
                         (network, name, type, rdata, cursor_seq, written_by)
                     VALUES ('alpha', 'printer.lan', 'a', '10.0.0.5', 3, 'peer:1000'),
                            ('beta', 'printer.lan', 'a', '10.0.0.6', 4, 'peer:1000');",
                )
                .unwrap();
        }

        let database = Database::open(store.path()).unwrap();
        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);

        let connection = Connection::open(store.path()).unwrap();

        // Both of the tables added since are there and empty. An
        // option value invented here would answer a client with a
        // router nobody configured, and a forwarded name invented here
        // would send a name out of a network that had been told it was
        // authoritative for it.
        for table in ["dhcp_option", "forward_name"] {
            let rows: i64 = connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap_or_else(|error| panic!("reading {table}: {error}"));
            assert_eq!(rows, 0, "{table}");
        }

        // And what the database already held is still exactly what it
        // held, each row with the position it was written at.
        let records: Vec<(String, String, i64)> = connection
            .prepare("SELECT network, rdata, cursor_seq FROM static_record ORDER BY network, rdata")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert_eq!(
            records,
            vec![
                ("alpha".to_owned(), "10.0.0.5".to_owned(), 3),
                ("beta".to_owned(), "10.0.0.6".to_owned(), 4),
            ]
        );
    }

    #[test]
    fn an_event_written_before_the_store_named_its_writer_is_readable_afterwards() {
        // The two state backfills chained, from the last version that
        // had neither. A database at five holds events whose state
        // says nothing about who made the write -- the migration that
        // taught every writer to record it stamped the column and the
        // log's actor and left these alone -- and a consumer applies a
        // state as a resource's whole description, so a key the
        // writers put there and these states lack is an event no
        // current build can read. Five is therefore where this has to
        // start; the test above starts one version back and is about
        // the other half.
        let store = TempStore::new("event-states");
        let pre_attribution = 5;

        {
            let connection = Connection::open(store.path()).unwrap();
            connection
                .execute_batch("PRAGMA foreign_keys = ON;")
                .unwrap();

            for migration in MIGRATIONS.iter().filter(|m| m.version <= pre_attribution) {
                connection.execute_batch(migration.sql).unwrap();
            }
            connection
                .execute_batch(&format!("PRAGMA user_version = {pre_attribution};"))
                .unwrap();

            // Two networks over the same addresses, as above, and the
            // events those writes left in the shape the store wrote
            // then: every key a writer composes today except the
            // writer itself. The deletion is here because its state is
            // its absence, and a backfill that gave one a writer would
            // be a resource that came back.
            connection
                .execute_batch(
                    "INSERT INTO network (name, cursor_seq) VALUES ('alpha', 1), ('beta', 2);
                     INSERT INTO address_range
                         (network, name, first_address, last_address, cursor_seq)
                     VALUES ('alpha', 'pool', 167772170, 167772260, 3),
                            ('beta', 'pool', 167772170, 167772260, 4);
                     INSERT INTO attachment (namespace, ifname, network, cursor_seq)
                     VALUES ('ns-alpha', 'eth0', 'alpha', 5);
                     INSERT INTO event_log (network, kind, resource_id, state, recorded_at)
                     VALUES ('alpha', 'network', 'alpha',
                             json_object('name', 'alpha'), 1700000000),
                            ('alpha', 'attachment', 'ns-alpha/eth0',
                             json_object('network', 'alpha', 'namespace', 'ns-alpha',
                                         'ifname', 'eth0'), 1700000001),
                            ('alpha', 'network', 'alpha', NULL, 1700000002);",
                )
                .unwrap();
        }

        let database = Database::open(store.path()).unwrap();
        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
        drop(database);

        let connection = Connection::open(store.path()).unwrap();
        let states: Vec<(String, Option<String>, String)> = connection
            .prepare("SELECT kind, state, actor FROM event_log ORDER BY seq")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();

        // Compared as text rather than key by key, because a snapshot
        // and the event of the same write are compared as text: the
        // writer has to sit where the writers put it, last, and the
        // network's lease time where the migration after this one puts
        // it.
        assert_eq!(
            states,
            vec![
                (
                    "network".to_owned(),
                    Some(
                        r#"{"name":"alpha","lease_seconds":43200,"accept_client_names":false,"written_by":"unrecorded"}"#
                            .to_owned()
                    ),
                    "unrecorded".to_owned(),
                ),
                (
                    "attachment".to_owned(),
                    Some(
                        r#"{"network":"alpha","namespace":"ns-alpha","ifname":"eth0","written_by":"unrecorded"}"#
                            .to_owned()
                    ),
                    "unrecorded".to_owned(),
                ),
                ("network".to_owned(), None, "unrecorded".to_owned()),
            ]
        );
    }

    #[test]
    fn a_database_ahead_of_the_code_refuses_to_open_and_names_both_versions() {
        let store = TempStore::new("ahead");
        let ahead = SCHEMA_VERSION + 1;

        drop(Database::open(store.path()).unwrap());

        // Written with the engine directly, because the point is a
        // database some future teneral migrated and this one cannot:
        // no code in this build will put that version in the header.
        let connection = Connection::open(store.path()).unwrap();
        connection
            .execute_batch(&format!("PRAGMA user_version = {ahead};"))
            .unwrap();
        drop(connection);

        let refusal = Database::open(store.path()).unwrap_err();

        match &refusal {
            Error::SchemaAhead {
                path,
                database,
                code,
            } => {
                assert_eq!(path, store.path());
                assert_eq!(*database, ahead);
                assert_eq!(*code, SCHEMA_VERSION);
            }
            other => panic!("expected a refusal naming both versions, got {other:?}"),
        }

        // An operator reads the message, not the variant, so the
        // message is what has to carry both numbers.
        let message = refusal.to_string();
        assert!(message.contains(&ahead.to_string()), "{message}");
        assert!(message.contains(&SCHEMA_VERSION.to_string()), "{message}");
    }
}
