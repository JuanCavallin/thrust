# Migrating from the Node `tide-board` plugin

The Rust `tide` binary replaces the Node `tide-board` plugin (marketplace `tide-local`). It reads
the same board database, so your boards and tasks carry over.

Read step 4 first: the migration is one-way.

1. **Install the binary.** Follow the install section of the README (`install.sh` or
   `install.ps1`). Check it with `tide --version`.
2. **Remove the Node plugin.**
   ```sh
   claude plugin uninstall tide-board@tide-local
   claude plugin marketplace remove tide-local
   ```
3. **Add this marketplace and its plugins.**
   ```sh
   claude plugin marketplace add JuanCavallin/thrust
   claude plugin install tide-board@tide-board
   claude plugin install tide-board-ui@tide-board
   ```
4. **First `tide` command migrates the database to v4.** The Node plugin writes v3 files at
   `~/.tide/board.sqlite` (or `TIDE_BOARD_DB`). The first `tide` command that opens it upgrades
   it in place. There is no way back: after that the Node plugin refuses to open the file. Copy
   the file first if you want a rollback point.
5. **Run `tide doctor`.** It reports the binary, the database version, both plugins if any
   remain, and the billing environment (names only, never values). Fix what it lists, then run
   `tide db check`, which should report no errors.
