# Review rules

These are the rules plan and pull request reviewers apply.

- A migration: refuse a plan that renames, retypes or drops a column in one release without saying why that is safe. The pull request says to back up the database before the deploy.
- A migration that replaces a column: refuse a plan that stops writing the old column in the same release that adds the new one, without saying why that is safe.
- A pull request that changes or removes an existing line of src/db/migration-checksums.txt is refused; only appending is allowed.

---
**Sources:** `CLAUDE.md`, `src/db/migration-checksums.txt`, `src/db/tests.rs`
**Last verified:** 2026-12-28 against commit `86b31af`
