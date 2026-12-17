# rcmd

A lightweight, keyboard-driven, dual-pane file manager for the Windows
terminal, in the spirit of Norton Commander.

It is one small `rcmd.exe` with nothing to install, which makes it a good fit
for Windows Server Core and other machines without Explorer, and for anyone
who would rather stay in the terminal. Besides the usual copy, move and
delete it shows what Explorer hides (Mark of the Web, alternate data
streams, signatures, hashes) and opens SFTP, FTPS and FTP servers as panes.

**Status: preview.** It is new and has had little real-world use. Keep
backups of anything that matters, and please report what breaks.

Written in Rust. Open source under the MIT licence.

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
| Enter | Enter the selected folder, browse a `.zip`, or open the file with its default program |
| Backspace | Parent folder, cursor lands on the folder you left |
| Alt+Left, Alt+Right | Back and forward through the folders this pane visited |
| Ctrl+G | Go to a typed path or server (`sftp://`, `ftps://` or `ftp://user@host/path`). Accepts `\\server\share`, `\\server`, `~`, `%VAR%`, relative paths and quoted paths. A file path goes to its folder with the cursor on the file |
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
| Alt+D | Mark what differs between the two panes: missing on the other side, different size, or newer |
| Ctrl+O | Command line: run a command in the current folder, see its output, Enter returns |
| Alt+F7, Ctrl+F | Find by name below the current folder. `*` and `?` work; without them the text may appear anywhere in the name. Enter on a hit goes to it |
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
move run on a worker thread with a progress bar (percent, amount, speed and time
left), and Esc cancels, also in the middle of a large file. A cancelled
copy leaves the files that were finished and removes the one in progress.

The viewer reads the first 4 MiB of a file. It picks hex for binary files
and text otherwise, understands UTF-8 and UTF-16, and replaces control
characters so a file cannot send commands to the terminal.

Enter on a `.zip` opens a browser for what is inside. Enter or F3 views a
stored file, Backspace goes up, F5 unpacks the item under the cursor and `a`
unpacks everything, both into the folder of the other pane. Unpacking never
overwrites, and stored names that try to leave the target folder (`..`,
absolute paths) are refused. This is a browser on top of the panes, not a
pane of its own, so copy into an archive is not there.

Network shares work through Windows: mapped drives are in the drive menu,
and Ctrl+G takes a path like `\\server\share`. Going to `\\server` alone
lists the folder shares of that server (hidden ones ending in `$` show with
Alt+H), and Backspace at the top of a share goes back to that list. A
delete on a share has no recycle bin, so Windows asks before it deletes
for good.

## Servers (SFTP, FTPS, FTP)

Press Ctrl+G and type `sftp://user@host/path`. Leave out the user for your
own user name, add `:port` after the host for a port other than 22, and
leave out the path to start in the folder the server puts you in. A server
folder is a normal pane: Enter, Backspace, history, bookmarks, filter, sort
and marks all work.

Signing in follows OpenSSH:

1. The server's key is checked against `~/.ssh/known_hosts`. A server that
   is not listed shows its SHA-256 fingerprint and asks; after a yes the
   key is added to the file. A server whose key differs from the one on
   record is refused, with no way to click through.
2. The SSH agent is tried, then the key files `id_ed25519`, `id_ecdsa` and
   `id_rsa` in `~/.ssh`. Key files with a passphrase work through the
   agent only.
3. If no key is accepted and the server takes passwords, rcmd asks for
   one. It is used for that sign in and not saved.

On a server:

- F5 and F6 copy and move between this computer and the server, or within
  the server, into the folder you give. F6 with just a new name renames.
  When something is in the way you get the same overwrite, skip or keep
  both choice, asked before anything is written.
- F7 makes a folder, F3 views a file, F8 deletes. **A delete on a server
  is for good**; there is no recycle bin.
- Not there yet on a server: properties, hashes, search, the command line,
  folder sizes, opening files with a local program, and reading
  `~/.ssh/config`.

The SSH code is libssh2 built against OpenSSL on every system, so key
files in the current OpenSSH format and ed25519 keys work on Windows too.

### FTPS and FTP

`ftps://user@host/path` and `ftp://user@host/path` work the same way in a
pane, with the default port 21.

- **`ftps://`** switches the connection to TLS before the password is sent
  (explicit FTPS) and encrypts file transfers too. The server's
  certificate must be valid for the host name and come from an authority
  Windows trusts. For a private authority, put its certificate in a PEM
  file and name that file in `RCMD_FTPS_CA_FILE`. There is no "connect
  anyway" for a bad certificate.
- **`ftp://`** encrypts nothing. rcmd says so and asks before every
  connection, because the password and the files can be read and changed
  on the way.
- The password is asked for at each sign in and never saved. The user
  `anonymous` is signed in without a prompt.
- One FTP connection moves one file at a time. A copy from one folder to
  another on the same FTP server is refused (a move works, as it is a
  rename), and a pane on that server waits while a transfer runs.
- Implicit FTPS (the old port 990 style) is not supported.

`RCMD_SSH_DIR` points rcmd at another folder than `~/.ssh` for keys and
`known_hosts`.

Folders are read on a background thread. A folder that answers within a
blink just appears; a slow one (a network share, a huge folder) shows
"loading" in the pane title while the keyboard keeps working. Both panes
are checked every two seconds and reload when files were added, removed or
renamed. A file whose content changed does not change its folder, so use
Ctrl+R to see new sizes.

The properties panel shows what Explorer hides: whether a file carries the
Mark of the Web and which address it was downloaded from, and any alternate
data streams attached to it. Owner and signature are looked up through
Windows PowerShell in the background, so catalog signed system files are
reported correctly; the path is passed as data and never as part of a
command.

rcmd remembers both folders, the sort mode, the hidden files setting and the
bookmarks in `%APPDATA%\rcmd\state.txt` (set `RCMD_STATE_FILE` to use another
file). Folders given on the command line win: `rcmd C:\left D:\right`.

## Config file

Optional. `%APPDATA%\rcmd\config.txt`, or the file named in
`RCMD_CONFIG_FILE`. Anything left out keeps its default, and lines that are
not understood are reported in the status line at start.

    [colors]
    # border, inactive, cursor, cursor-text, marked, folder, hidden,
    # header, dialog. A colour name or #rrggbb.
    cursor = blue
    marked = #ffaa00

    [keys]
    # key = action, or key = none to unbind.
    ctrl+h = toggle-hidden
    shift+f5 = copy-path

Keys are written like `f5`, `ctrl+f3`, `shift+f9`, `alt+h`, `insert`,
`delete`, `alt+left`. A letter needs Ctrl or Alt, because plain typing
filters the pane. Cursor keys, Enter, Backspace, Tab and Esc are fixed.

Actions: `help`, `properties`, `view`, `copy`, `move`, `new-folder`,
`delete`, `next-sort`, `reverse-sort`, `sort-name`, `sort-extension`,
`sort-date`, `sort-size`, `quit`, `back`, `forward`, `bookmarks`, `mark`,
`mark-all`, `reload`, `toggle-hidden`, `drive-left`, `drive-right`,
`copy-path`, `compare-files`, `compare-panes`, `search`, `command-line`,
`go-to`.

## Downloads

Every CI run on Windows uploads a release build as the artifact
`rcmd-windows` (Actions tab, open a run, Artifacts). Pushing a tag like
`v0.2.0` runs `.github/workflows/release.yml`, which builds `rcmd.exe` and
publishes it as a GitHub release with its SHA-256. The file is not code
signed.

## Roadmap

Done: browsing, drives, file operations with an overwrite choice, opening
files, filter and multi select, sort modes, viewer, history, bookmarks,
remembered state, properties with hashes and Mark of the Web, copy path,
file compare, folder sizes, background loading, auto refresh, search,
comparing the two panes, command line, config file, zip browsing, release
workflow.

Next:

1. Acting on search results as a list (copy, move, delete).
2. Archives as real panes, and more formats than zip.
4. Code signing for releases.
5. Graphical front end on the same core.
