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
4. **First `tide` command migrates the database to v5.** The Node plugin writes v3 files at
   `~/.tide/board.sqlite` (or `TIDE_BOARD_DB`). The first `tide` command or hook that opens it
   upgrades it in place, and after that the Node plugin refuses to open the file. Before
   upgrading, `tide` copies the file to `board.sqlite.v3.bak` next to it (a later upgrade of a
   v4 or v5 file makes `.v4.bak` or `.v5.bak` the same way). If the copy fails, the upgrade does
   not run. An existing copy is never overwritten. To roll back, stop every Claude Code session,
   delete `board.sqlite-wal` and `board.sqlite-shm` if they exist, then copy the `.bak` file
   over `board.sqlite`.
5. **Run `tide doctor`.** It reports the binary, the database version, both plugins if any
   remain, and the billing environment (names only, never values). Fix what it lists, then run
   `tide db check`, which should report no errors.
