mod api;
mod app;
mod creds;
mod input;
mod model;
mod ui;
mod vault;

use std::{error::Error, fs, io::stdout, sync::mpsc, thread, time::Duration};

use ratatui::{
    DefaultTerminal,
    crossterm::{
        event::{
            self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind,
            KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
        },
        execute,
        terminal::supports_keyboard_enhancement,
    },
};

const DEFAULT_BASE: &str = "https://webclient.it-enterprise.com";

const USAGE: &str = "\
ite-cli - time tracking for IT-Enterprise PLU

  ite-cli           open the app (press ? inside for the keys)
  ite-cli logout    forget the stored login and password

ITE_API_BASE overrides the server address.";

fn main() -> Result<(), Box<dyn Error>> {
    let base = std::env::var("ITE_API_BASE").unwrap_or_else(|_| DEFAULT_BASE.into());
    let base = base.trim_end_matches('/').to_string();
    // Another server gets its own password and its own local data.
    let profile = base.split_once("://").map_or(base.as_str(), |x| x.1).to_string();

    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("logout") => {
            let found = creds::delete(&profile);
            println!("{}", if found { "Login and password removed." } else { "Nothing was stored." });
            return Ok(());
        }
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            return Ok(());
        }
        Some("-V" | "--version") => {
            println!("ite-cli {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(other) => return Err(format!("unknown command {other}\n\n{USAGE}").into()),
    }

    let dirs = directories::ProjectDirs::from("", "", "ite-cli").ok_or("no home directory")?;
    let dir = dirs.data_local_dir().to_path_buf();
    fs::create_dir_all(&dir)?;
    // Two copies would overwrite each other's unsent entries.
    let lock = fs::File::create(dir.join("lock"))?;
    if let Err(fs::TryLockError::WouldBlock) = lock.try_lock() {
        return Err("ite-cli is already running in another window".into());
    }

    let vault = match vault::Vault::unlock() {
        Ok(v) => Some(v),
        // Starting anyway would set unsent entries aside as unreadable.
        Err(e) if vault::any_sealed(&dir)? => {
            return Err(format!("the local data is encrypted, but its key cannot be read: {e}").into());
        }
        Err(_) => None,
    };
    let stored = creds::load(&profile);
    let (req_tx, req_rx) = mpsc::channel();
    let (resp_tx, resp_rx) = mpsc::channel();
    let worker_profile = profile.clone();
    thread::spawn(move || api::worker(base, worker_profile, req_rx, resp_tx));
    let mut app = app::App::new(req_tx, dir, profile, stored, vault);

    let mut terminal = ratatui::init();
    // Without this protocol a terminal cannot tell Ctrl+Enter from Enter. The Windows
    // console reports such keys natively and does not need it.
    let enhanced = !cfg!(windows) && supports_keyboard_enhancement().unwrap_or(false);
    app.basic_keys = !cfg!(windows) && !enhanced;
    if enhanced {
        let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
        execute!(stdout(), PushKeyboardEnhancementFlags(flags))?;
    }
    let _ = execute!(stdout(), EnableBracketedPaste);

    let result = run(&mut terminal, &mut app, &resp_rx);

    let _ = execute!(stdout(), DisableBracketedPaste);
    if enhanced {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    ratatui::restore();
    result
}

fn run(
    terminal: &mut DefaultTerminal,
    app: &mut app::App,
    responses: &mpsc::Receiver<api::Resp>,
) -> Result<(), Box<dyn Error>> {
    while !app.quit {
        terminal.draw(|f| ui::draw(f, app))?;
        if event::poll(Duration::from_millis(80))? {
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => app.on_key(k),
                Event::Paste(s) => app.on_paste(&s),
                _ => {}
            }
        }
        while let Ok(r) = responses.try_recv() {
            app.on_resp(r);
        }
        app.tick();
    }
    Ok(())
}
