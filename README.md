# rcmd

A keyboard-driven, dual-pane terminal file manager inspired by Norton Commander.

Written in Rust for Windows, with speed as the first goal. The terminal
version comes first. A graphical front end can be added later on top of the
same core library.

## Layout

    Cargo.toml              workspace
    crates/rc-core          directory listing, sorting, pane state, drives. No UI code.
    crates/rc-tui           terminal front end (ratatui + crossterm), builds rcmd.exe

Keep file system logic in `rc-core` and drawing and key handling in `rc-tui`.
That split is what makes a second front end cheap later.

## Build and run

    cargo run -p rc-tui              debug build
    cargo build --release            optimized, target\release\rcmd.exe
    cargo test                       unit tests, plus Windows tests on Windows

Every pull request is built, linted and tested on Windows and Linux by
GitHub Actions (`.github/workflows/ci.yml`). The Windows tests in
`crates/rc-core/tests/windows.rs` cover what cannot run elsewhere: the
recycle bin, the drive list, hidden files, junctions and moves between
drives.

Both panes start where you left them last time, or in the current directory
on the first run.

## Keys

| Key | Action |
| --- | --- |
| F1 | Key list |
| Tab | Switch pane |
| Up, Down, PgUp, PgDn, Home, End | Move the cursor |
| Enter | Enter the selected folder, or open the file with its default program |
| Backspace | Parent folder, cursor lands on the folder you left |
| Alt+Left, Alt+Right | Back and forward through the folders this pane visited |
| Ctrl+D | Bookmarks: Enter goes there, `a` adds the current folder, `d` removes |
| typing | Filter the pane to names that contain the text. Backspace edits it, Esc clears it |
| Insert, Space | Mark or unmark the entry and step down (Space only while no filter is typed) |
| Ctrl+A | Mark every row on screen |
| Esc | Clear the filter, and when there is none, clear the marks |
| Alt+H | Show or hide hidden files |
| F9 | Next sort mode: name, extension, size, date |
| Shift+F9 | Flip the sort direction |
| Ctrl+F3, Ctrl+F4, Ctrl+F5, Ctrl+F6 | Sort by name, extension, date, size. The same key again flips the direction |
| Ctrl+R | Reload the pane |
| Alt+F1, Alt+F2 | Drive menu for the left or right pane (type a letter to jump) |
| F3 | View the file: text or hex, F4 switches, Esc closes |
| F5 | Copy |
| F6 | Move or rename |
| F7 | New folder |
| F8, Delete | Delete to the recycle bin, after a confirm |
| F10, Ctrl+Q | Quit |

Folders always stay above files. Size sorts largest first and date newest
first; name and extension sort A to Z. The arrow in the column header shows
the direction, and each pane keeps its own sort when you change folder. The
pane footer shows the item count and the total size of the files listed.

F5, F6 and F8 act on the marked entries, or on the entry under the cursor
when nothing is marked. Marks stay when the filter hides their rows, so you
can filter, mark, change the filter and mark more.

F5 and F6 ask for a destination with the other pane's folder filled in. Type
a folder to copy or move into it, or a new name to copy or rename to that
name. A name without a path is taken from the current folder. Ctrl+U clears
the box. With several items marked the destination must be an existing
folder, and the run stops at the first item that fails.

When something with the same name is already at the destination, rcmd asks
before it changes anything: overwrite (folders are merged, files inside are
replaced), skip the existing items, keep both under a name like
`report (2).txt`, or cancel. A file is never written over itself. Copy and
move run on a worker thread with a progress box, and Esc cancels. A
cancelled copy leaves the part that was already copied.

The viewer reads the first 4 MiB of a file. It picks hex for binary files
and text otherwise, understands UTF-8 and UTF-16, and replaces control
characters so a file cannot send commands to the terminal.

rcmd remembers both folders, the sort mode, the hidden files setting and the
bookmarks in `%APPDATA%\rcmd\state.txt` (set `RCMD_STATE_FILE` to use another
file). Folders given on the command line win: `rcmd C:\left D:\right`.

## Roadmap

1. Done: copy, move and rename, new folder, delete to the recycle bin, and
   an overwrite, skip or keep both choice. Still open: byte level progress
   for single large files.
2. Done: open files with the default program on Enter.
3. Done: multi select and type to filter.
4. Done: sort modes and a size total in the pane footer.
5. Refresh when a folder changes on disk, and background loading for very
   large or slow folders.
6. Done: viewer (F3), folder history, bookmarks, remembered state.
   Still open: command line at the bottom.
7. Graphical front end on the same core.
