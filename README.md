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
| Insert, Space | Mark or unmark the entry and step down (Space only while no filter is typed). Space on a folder also calculates its size |
| Ctrl+A | Mark every row on screen |
| Esc | Clear the filter, and when there is none, clear the marks |
| Alt+H | Show or hide hidden files |
| F9 | Next sort mode: name, extension, size, date |
| Shift+F9 | Flip the sort direction |
| Ctrl+F3, Ctrl+F4, Ctrl+F5, Ctrl+F6 | Sort by name, extension, date, size. The same key again flips the direction |
| Ctrl+R | Reload the pane |
| Alt+F1, Alt+F2 | Drive menu for the left or right pane (type a letter to jump) |
| F2 | Properties: times, attributes, owner, signature, Mark of the Web, streams. `h` in the panel calculates SHA-256, `c` copies it |
| F3 | View the file: text or hex, F4 switches, Esc closes |
| Ctrl+P | Copy the path to the clipboard: full, quoted, name only, or folder |
| Alt+C | Compare the files under the two cursors, byte for byte |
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

The properties panel shows what Explorer hides: whether a file carries the
Mark of the Web and which address it was downloaded from, and any alternate
data streams attached to it. Owner and signature are looked up through
Windows PowerShell in the background, so catalog signed system files are
reported correctly; the path is passed as data and never as part of a
command.

rcmd remembers both folders, the sort mode, the hidden files setting and the
bookmarks in `%APPDATA%\rcmd\state.txt` (set `RCMD_STATE_FILE` to use another
file). Folders given on the command line win: `rcmd C:\left D:\right`.

## Roadmap

Done: browsing, drives, file operations with an overwrite choice, opening
files, filter and multi select, sort modes, viewer, history, bookmarks,
remembered state, properties with hashes and Mark of the Web, copy path,
file compare, folder sizes.

Next:

1. Background loading for large or slow folders, and refresh when a folder
   changes on disk.
2. Recursive search by name, and comparing the two panes.
3. Command line at the bottom, config file, archive browsing.
4. Byte level progress for single large files.
5. Graphical front end on the same core.
