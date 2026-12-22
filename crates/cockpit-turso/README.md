# cockpit-turso

The state database's connections, transactions, migrations, backup and change capture.

It owns the state database's infrastructure: opening the one Turso file (single opener, change
capture on), write and read transactions, the ordered migration runner, online backup and
offline restore. It owns no feature queries: each capability owns its own SQL and migrations,
receives a transaction from its caller and runs SQL through `cockpit_turso::sql` (report 02,
report 04).

Change capture also gives the feed what it needs and nothing more: `watch_commits` wakes
watchers after each commit (never a rollback), and `discard_changes` drops whole old commits
while keeping the newest, so commit revisions never repeat (#41); `retained_changes` counts
what is kept.

Maintenance (#406): `checkpoint` runs `PRAGMA wal_checkpoint(TRUNCATE)` under the writer,
`file_sizes` reports the database and WAL files, `backup_into` writes a `VACUUM INTO` copy
named `state-<secs>.db` into a private directory, `backups` lists them newest first and
`remove_backups_beyond` keeps the newest N and removes partial copies. `write_without_images` is a
write transaction whose change capture records row ids but no before or after images, so
retention does not copy what it removes into the change history. `backup_closed` copies a
closed database without migrating it, for an upgrade (#1497). Every copy is readable by its
owner alone. A `restore` cut short keeps the database closed until it is run again, and
refuses a backup that is its own target or whose last commits are in a WAL. In-place `VACUUM` is
not offered: it is experimental in Turso (report 04, `../../docs/decisions/2026-11-04-406-database-retention.md`).

## Dependency edges

- Depends on: `turso` (SQLite-compatible mode, no MVCC or experimental flags) and `tokio`
  (`sync` only, for the single writer connection).
- Depends on no `cockpit-*` crate.
- Every capability that stores state depends on it; no other workspace member depends on
  `turso` directly, so every connection carries change capture and the single-writer rule.

`tests/crate_graph.rs` enforces both edge rules.
