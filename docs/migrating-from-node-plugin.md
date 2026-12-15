# Migrating from the Node `tide-board` plugin

The Rust `thrust` binary replaces the Node `tide-board` plugin (marketplace `tide-local`). It reads
the same board database, so your boards and tasks carry over.

Read step 4 first: the migration is one-way.

1. **Install the binary.** Follow the install section of the README (`install.sh` or
   `install.ps1`). Check it with `thrust --version`.
2. **Remove the Node plugin.**
   ```sh
   claude plugin uninstall tide-board@tide-local
   claude plugin marketplace remove tide-local
   ```
3. **Add this marketplace and its plugins.**
   ```sh
   claude plugin marketplace add JuanCavallin/thrust
   claude plugin install thrust-board@thrust-board
   claude plugin install thrust-board-ui@thrust-board
   ```
4. **First `thrust` command migrates the database to v4.** The Node plugin writes v3 files at
   `~/.thrust/board.sqlite` (or `THRUST_BOARD_DB`). The first `thrust` command that opens it upgrades
   it in place. There is no way back: after that the Node plugin refuses to open the file. Copy
   the file first if you want a rollback point.
5. **Run `thrust doctor`.** It reports the binary, the database version, both plugins if any
   remain, and the billing environment (names only, never values). Fix what it lists, then run
   `thrust db check`, which should report no errors.
