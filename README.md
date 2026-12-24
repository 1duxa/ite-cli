# ite-cli

Terminal time tracking for IT-Enterprise PLU, a keyboard version of
[PLU Editor](https://sergeymaximenko.github.io/PluEditor/).

    ite-cli            # open the app, ? shows all keys
    ite-cli logout     # forget the stored login and password

## Install or update

The repository is private, so downloads need the GitHub CLI, logged in with
`gh auth login`.

Linux (`~/.local/bin` must be in `PATH`):

    mkdir -p ~/.local/bin
    gh release download -R 1duxa/ite-cli -p ite-cli-linux-x86_64 -O ~/.local/bin/ite-cli --clobber
    chmod +x ~/.local/bin/ite-cli

Windows (PowerShell; WindowsApps is already in `PATH`):

    gh release download -R 1duxa/ite-cli -p ite-cli-windows-x86_64.exe -O "$env:LOCALAPPDATA\Microsoft\WindowsApps\ite-cli.exe" --clobber

From source: `cargo install --path .`

To release, raise `version` in `Cargo.toml`, run `cargo build` so that `Cargo.lock`
follows, commit, then push a matching tag: `git tag v0.2.0 && git push origin main v0.2.0`.

## Use

Entries are saved locally as you type them and reach the server only on
**Ctrl+Enter**. The badge in the top right shows `SYNC-ed` or how many are waiting.

| Keys | Fallback | |
|---|---|---|
| Alt+1 / Alt+2 | Tab | task buffer / time log |
| 1, 11… | | assign the buffer task with that number |
| Ctrl+Alt+1…9 | | the same while editing |
| Ctrl+Enter | F5, S | sync |
| h l, j k | arrows | day, entry |
| a, i, t | | add, edit, pick a task |

The buffer grows as you fill it: **Alt+1**, then **a** searches for a task and puts it
into the first empty slot. Typing `1` assigns task 1 at once if no other number
starts with 1. Otherwise a box opens: **Enter** takes 1, another `1` takes 11.

Assigning a task to a new record puts its `COMMENT1` (the reply line of a support
ticket) into the description and nothing else: without a comment the box stays
empty for your own text. A record already on the server keeps its description.
Assigning also copies the task's pricing type `KITT`. **m** switches
the entry between the customer paying (empty) and us paying (`А`). Both need a server whose `GetPld` returns `comment1` and `kitt`, and
whose `GetPlu`, `AddPlu` and `UpdPlu` handle `KITT`.

The fallbacks are for terminals that cannot report the first set: Ctrl+Enter
needs the kitty keyboard protocol (foot, kitty, WezTerm, Ghostty, Alacritty), and
Windows Terminal uses Ctrl+Alt+digit to switch its own tabs. Letter keys also
work with a Ukrainian or Russian layout active.

The password is kept in Windows Credential Manager, macOS Keychain, or on Linux
in the Secret Service keyring. Without a keyring service, Linux falls back to the
kernel keyring, which is memory only and is cleared on reboot.
