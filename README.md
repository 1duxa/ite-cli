# ite-cli

Terminal time tracking for IT-Enterprise PLU, a keyboard version of
[PLU Editor](https://sergeymaximenko.github.io/PluEditor/).

    cargo install --path .
    ite-cli            # open the app, ? shows all keys
    ite-cli logout     # forget the stored login and password

Entries are saved locally as you type them and reach the server only on
**Ctrl+Enter**. The badge in the top right shows `SYNC-ed` or how many are waiting.

| Keys | Fallback | |
|---|---|---|
| Ctrl+1 / Ctrl+2 | F1 / F2 | tasks / time tracking |
| Alt+1 / Alt+2 | Tab | task buffer / time log |
| Ctrl+Alt+1…9 | 1…9 | assign a buffer task to the entry |
| Ctrl+Enter | F5, S | sync |
| h l, j k | arrows | day, entry |
| a, i, t | | add, edit, pick a task |

The fallbacks are for terminals that cannot report the first set: Ctrl+digit
needs the kitty keyboard protocol (foot, kitty, WezTerm, Ghostty, Alacritty), and
Windows Terminal uses Ctrl+Alt+digit to switch its own tabs. Letter keys also
work with a Ukrainian or Russian layout active.

The password is kept in Windows Credential Manager, macOS Keychain, or on Linux
in the Secret Service keyring. Without a keyring service, Linux falls back to the
kernel keyring, which is memory only and is cleared on reboot.
