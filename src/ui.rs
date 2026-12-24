//! Drawing. Reads the application state, never changes it.

use chrono::{Datelike, Local, NaiveDate, Timelike, Weekday};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Cell, Clear, List, ListState, Paragraph, Row, Table, TableState, Wrap},
};

use crate::{
    app::{App, Edit, Login, Mode, Number, PLACES, Pane, Picker, Sync, Target, day_index, overlaps},
    input::TextInput,
    model::{DESC_MAX, Entry, Status, WE_PAY, desc_len, hhmm, last_day, same_month},
};

const ACCENT: Color = Color::Cyan;
const DIM: Color = Color::DarkGray;

pub fn draw(f: &mut Frame, app: &App) {
    let [head, body, foot] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(5), Constraint::Length(2)]).areas(f.area());
    if let Mode::Login(l) = &app.mode {
        return login(f, l);
    }
    header(f, app, head);
    let [left, right] = Layout::horizontal([Constraint::Percentage(27), Constraint::Min(40)]).areas(body);
    buffer(f, app, left);
    log(f, app, right);
    footer(f, app, foot);
    match &app.mode {
        Mode::Picker(p) => picker(f, app, p),
        Mode::Number(n) => number(f, app, n),
        Mode::Help => help(f),
        _ => {}
    }
}

fn block(title: impl Into<Line<'static>>, focused: bool) -> Block<'static> {
    let color = if focused { ACCENT } else { DIM };
    Block::bordered().border_type(BorderType::Rounded).border_style(color).title(title)
}

fn selected() -> Style {
    Style::new().bg(Color::Indexed(238)).add_modifier(Modifier::BOLD)
}

fn popup(f: &mut Frame, width: u16, height: u16) -> Rect {
    let a = f.area();
    let area = a.centered(
        Constraint::Length(width.min(a.width)),
        Constraint::Length(height.min(a.height)),
    );
    f.render_widget(Clear, area);
    area
}

/// A bordered text box. Scrolls to keep the cursor in view.
fn text_box(f: &mut Frame, area: Rect, title: impl Into<Line<'static>>, t: &TextInput, focused: bool, secret: bool) {
    let b = block(title, focused);
    let inner = b.inner(area);
    let shown = if secret {
        let mut s = TextInput::new(&"•".repeat(t.len()));
        s.cursor = t.cursor;
        s
    } else {
        t.clone()
    };
    let (lines, (row, col)) = shown.wrap(inner.width as usize);
    let skip = if focused { (row + 1).saturating_sub(inner.height as usize) } else { 0 };
    let style = if focused && t.replace { Style::new().reversed() } else { Style::new() };
    let text: Vec<Line> = lines.into_iter().skip(skip).map(|l| Line::from(Span::styled(l, style))).collect();
    f.render_widget(Paragraph::new(text).block(b), area);
    if focused && inner.height > 0 {
        f.set_cursor_position(Position::new(inner.x + col as u16, inner.y + (row - skip) as u16));
    }
}

fn header(f: &mut Frame, app: &App, area: Rect) {
    let mut left = Line::from(app.day.format(" %B %Y").to_string().bold());
    if let Some((key, second)) = app.state.running
        && let Some(e) = app.state.entries.iter().find(|e| e.key == key)
    {
        let past = Local::now().num_seconds_from_midnight().saturating_sub(u32::from(e.cur.from) * 60 + second);
        let time = format!(" REC {}:{:02}:{:02} ", past / 3600, past / 60 % 60, past % 60);
        left.push_span("   ");
        left.push_span(format!(" {}", light()).white().on_red());
        left.push_span(time.white().on_red().bold());
        left.push_span(" Space stops".fg(DIM));
    }
    let n = app.unsynced();
    let sync = match &app.sync {
        Sync::Pull { .. } => " Checking the server… ".black().on_yellow(),
        Sync::Push { left, .. } => format!(" Sending, {left} left… ").black().on_yellow(),
        Sync::Idle if n > 0 => {
            let key = if app.basic_keys { "S" } else { "Ctrl+Enter" };
            format!(" {n} not synced · {key} ").black().on_yellow()
        }
        Sync::Idle => " SYNC-ed ".black().on_green(),
    };
    let net = match (app.waiting > 0, app.online) {
        (true, _) => "loading ".fg(DIM),
        (_, false) => "offline ".red(),
        _ => "".into(),
    };
    let plain = if app.vault.is_none() { "data not encrypted ".yellow() } else { "".into() };
    let right = Line::from(vec![plain, net, format!("{} ", app.user).fg(DIM), sync]).right_aligned();
    let [l, r] = Layout::horizontal([Constraint::Min(0), Constraint::Length(right.width() as u16)]).areas(area);
    f.render_widget(left, l);
    f.render_widget(right, r);
}

fn footer(f: &mut Frame, app: &App, area: Rect) {
    let hint = match (&app.mode, app.pane) {
        (Mode::Edit(_), _) => "Tab/↑↓ next box · +/- 5 min in a time box · Alt+Enter new line · Enter/Esc done",
        (Mode::Picker(_), _) => "type to search · ↑↓ choose · Enter pick · Esc close",
        (Mode::Number(_), _) => "Enter pick · type the rest of the number · ↑↓ choose · Esc close",
        (_, Pane::Buffer) => "j/k move · Enter assign to entry · a add task · t change · J/K reorder · d remove · Alt+2 log · ? help",
        _ if app.anchor.is_some() => "j/k extend · t task · number: buffer task · m payer · w place · s comment · y copy · p paste · d delete · +/- 5 min · Esc end",
        _ => "a add · i edit · t task · number: buffer task · Space record · +/- 5 min · v select · s comment · ] unfinished day · ? help",
    };
    let msg = match &app.msg {
        Some((s, true)) => s.as_str().red(),
        Some((s, false)) => s.as_str().fg(ACCENT),
        None => "".into(),
    };
    f.render_widget(Paragraph::new(vec![msg.into(), hint.fg(DIM).into()]), area);
}

fn buffer(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.pane == Pane::Buffer && matches!(app.mode, Mode::Normal);
    let b = block(" Buffer · Alt+1 ", focused);
    let two_lines = b.inner(area).height >= 18;
    let items = app.state.buffer.iter().enumerate().map(|(i, t)| {
        let n = format!("{:>2} ", i + 1).fg(Color::Yellow);
        match t {
            None => vec![Line::from(vec![n, "·".fg(DIM)])],
            Some(t) => {
                let name = t.name.replace('\n', " ");
                if two_lines {
                    vec![vec![n, t.code().fg(ACCENT)].into(), format!("   {name}").into()]
                } else {
                    vec![vec![n, t.kpld.to_string().fg(ACCENT), " ".into(), name.into()].into()]
                }
            }
        }
    });
    let highlight = if focused { selected() } else { Style::new() };
    let mut state = ListState::default().with_selected(Some(app.slot));
    f.render_stateful_widget(List::new(items).highlight_style(highlight).block(b), area, &mut state);
}

fn log(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.pane == Pane::Log && matches!(app.mode, Mode::Normal);
    let live = |e: &&Entry| !e.deleted;
    let month: u32 = app
        .state
        .entries
        .iter()
        .filter(live)
        .filter(|e| same_month(e.cur.date, app.day))
        .map(|e| e.cur.minutes())
        .sum();
    let b = block(" Time log · Alt+2 ", focused)
        .title(Line::from(format!(" month {} ", hours(month))).right_aligned());
    let inner = b.inner(area);
    f.render_widget(b, area);
    let [strip, title, table, detail] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(2),
        Constraint::Length(8),
    ])
    .areas(inner);

    days(f, app, strip);

    let entries = app.day_entries(app.day);
    let total = entries.iter().copied().filter(live).map(|e| e.cur.minutes()).sum();
    let mut head = vec![
        app.day.format("%A, %d %B").to_string().bold(),
        format!("  {}", hours(total)).fg(ACCENT),
    ];
    if let Some((from, to)) = app.badges.get(&app.day) {
        head.push(format!("  office {}–{}", hhmm(*from), to.map(hhmm).unwrap_or_default()).fg(DIM));
    }
    if app.unfinished(app.day) {
        head.push(format!("  {} missing", hours(app.missing(app.day))).red());
    }
    if app.anchor.is_some() {
        head.push(format!("  {} selected", app.selection().len()).yellow().bold());
    }
    f.render_widget(Line::from(head), title);

    if entries.is_empty() {
        f.render_widget("No entries, press a to add one".fg(DIM), table);
    }
    let chosen = if app.anchor.is_some() { app.selection() } else { vec![] };
    let rows = entries.iter().map(|e| {
        let (mark, color) = if app.recording(e.key) { (light(), Color::Red) } else { mark(e) };
        let clash = !e.deleted && app.state.overlap(e.key, e.cur.date, e.cur.from, e.cur.to).is_some();
        let time = format!("{}–{}", hhmm(e.cur.from), hhmm(e.cur.to));
        let task = if e.cur.kpld == 0 { "no task".red() } else { e.cur.kpld.to_string().fg(ACCENT) };
        let desc = e.cur.desc.replace('\n', " ");
        let desc = if desc.is_empty() { "…".fg(DIM) } else { desc.into() };
        let row = Row::new([
            Cell::from(mark.fg(color)),
            Cell::from(if clash { time.red() } else { time.into() }),
            Cell::from(hours(e.cur.minutes())).fg(DIM),
            Cell::from(task),
            Cell::from(e.cur.kitt.clone().unwrap_or_default()).fg(Color::Yellow),
            Cell::from(desc),
        ]);
        let row = if e.deleted { row.crossed_out().fg(DIM) } else { row };
        if chosen.contains(&e.key) { row.bg(Color::Indexed(24)) } else { row }
    });
    let code = entries.iter().map(|e| e.cur.kpld.to_string().len()).max().unwrap_or(0).max(7);
    let widths = [
        Constraint::Length(1),
        Constraint::Length(11),
        Constraint::Length(5),
        Constraint::Length(code as u16),
        Constraint::Length(1),
        Constraint::Min(5),
    ];
    let at = entries.iter().position(|e| Some(e.key) == app.sel);
    let mut state = TableState::new().with_selected(at);
    f.render_stateful_widget(Table::new(rows, widths).row_highlight_style(selected()), table, &mut state);

    if let Some(e) = at.map(|i| entries[i]) {
        details(f, app, e, detail);
    }
}

/// The blinking light of a recorder.
fn light() -> &'static str {
    if Local::now().timestamp_subsec_millis() < 500 { "●" } else { " " }
}

fn mark(e: &Entry) -> (&'static str, Color) {
    match e.status() {
        _ if e.error.is_some() => ("!", Color::Red),
        Status::Synced => (" ", DIM),
        Status::New => ("+", Color::Green),
        Status::Modified => ("~", Color::Yellow),
        Status::Deleted => ("-", Color::Red),
    }
}

/// One column per day of the month; scrolls when they do not all fit.
fn days(f: &mut Frame, app: &App, area: Rect) {
    const W: usize = 5;
    let count = day_index(last_day(app.day)) + 1;
    let fit = (area.width as usize / W).max(1);
    let start = day_index(app.day).saturating_sub(fit / 2).min(count.saturating_sub(fit));
    let today = Local::now().date_naive();
    let mut lines = [vec![], vec![], vec![]];
    for d in start..(start + fit).min(count) {
        let day: NaiveDate = app.day.with_day0(d as u32).unwrap_or(app.day);
        let entries = app.day_entries(day);
        let total: u32 = entries.iter().filter(|e| !e.deleted).map(|e| e.cur.minutes()).sum();
        let dirty = entries.iter().any(|e| e.dirty());
        let weekend = matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        let mut style = Style::new().fg(if weekend { DIM } else { Color::Reset });
        if day == today {
            style = style.fg(ACCENT).bold();
        }
        let number_style = if app.unfinished(day) { style.fg(Color::Red).bold() } else { style };
        let hours_style = if dirty { style.fg(Color::Yellow) } else { style.fg(Color::Green) };
        let sum = if total == 0 && !dirty { "·".into() } else { hours(total) };
        for (line, text, mut style) in [
            (0, day.format("%a").to_string(), style),
            (1, day.format("%-d").to_string(), number_style),
            (2, sum, hours_style),
        ] {
            if day == app.day {
                style = style.reversed();
            }
            lines[line].push(Span::styled(format!("{text:^W$}"), style));
        }
    }
    f.render_widget(Paragraph::new(lines.map(Line::from).to_vec()), area);
}

fn details(f: &mut Frame, app: &App, e: &Entry, area: Rect) {
    let place = PLACES.iter().find(|p| p.0 == e.cur.place).map_or(e.cur.place.as_str(), |p| p.1);
    let mut lines = vec![];
    if e.cur.kpld == 0 {
        lines.push(Line::from("No task: type its buffer number, or t to search".red()));
    } else {
        lines.push(Line::from(vec![
            format!("{} {} {}  ", e.cur.kpld, e.cur.obj, e.cur.kzaj).fg(ACCENT),
            app.state.task(e.cur.kpld).map_or("", |t| &t.name).replace('\n', " ").into(),
        ]));
    }
    let clash = app.state.overlap(e.key, e.cur.date, e.cur.from, e.cur.to).filter(|_| !e.deleted);
    lines.push(match e.error.clone().or(clash.map(overlaps)) {
        Some(err) => Line::from(format!("Attention: {err}").red()),
        None => {
            let payer = match e.cur.kitt.as_deref() {
                None => String::new(),
                Some("") => " · customer pays (m changes)".into(),
                Some(WE_PAY) => " · we pay (m changes)".into(),
                Some(other) => format!(" · pricing type {other} (m changes)"),
            };
            Line::from(vec![place.fg(DIM), " (w changes)".fg(DIM), payer.fg(DIM)])
        }
    });
    let [info, boxes] = Layout::vertical([Constraint::Length(2), Constraint::Min(3)]).areas(area);
    f.render_widget(Paragraph::new(lines), info);

    let [desc, times] = Layout::horizontal([Constraint::Min(10), Constraint::Length(11)]).areas(boxes);
    let [from, to] = Layout::vertical([Constraint::Length(3), Constraint::Length(3)]).areas(times);
    let shown;
    let (inputs, focus) = match &app.mode {
        Mode::Edit(Edit { key, boxes, focus }) if *key == e.key => (boxes, Some(*focus)),
        _ => {
            shown = [e.cur.desc.clone(), hhmm(e.cur.from), hhmm(e.cur.to)].map(|s| TextInput::new(&s));
            (&shown, None)
        }
    };
    let used = desc_len(&inputs[0].text());
    let count = format!("{used}/{DESC_MAX} ");
    let count = if used > DESC_MAX { count.red().bold() } else { count.fg(DIM) };
    let title = Line::from(vec![" Description ".into(), count]);
    for (i, (area, title)) in [(desc, title), (from, " From ".into()), (to, " To ".into())].into_iter().enumerate() {
        text_box(f, area, title, &inputs[i], focus == Some(i), false);
    }
}

fn picker(f: &mut Frame, app: &App, p: &Picker) {
    let area = popup(f, f.area().width * 4 / 5, f.area().height * 2 / 3);
    let [query, list] = Layout::vertical([Constraint::Length(3), Constraint::Min(3)]).areas(area);
    let title = match &p.target {
        Target::Entries(keys) if keys.len() > 1 => format!(" Task for {} entries ", keys.len()),
        Target::Entries(_) => " Task for this entry ".into(),
        Target::Slot(_) => " Task for this buffer slot ".into(),
    };
    text_box(f, query, title, &p.query, true, false);
    let found = app.find_tasks(&p.query.text());
    let items = found.iter().map(|t| {
        Line::from(vec![format!("{}  ", t.code()).fg(ACCENT), t.name.replace('\n', " ").into()])
    });
    let mut state = ListState::default()
        .with_selected((!found.is_empty()).then(|| p.sel.min(found.len() - 1)));
    let b = block(format!(" {} found ", found.len()), false);
    f.render_stateful_widget(List::new(items).highlight_style(selected()).block(b), list, &mut state);
}

fn number(f: &mut Frame, app: &App, n: &Number) {
    let found = app.state.numbered(&n.digits);
    let area = popup(f, f.area().width * 3 / 5, (found.len() as u16 + 5).min(f.area().height * 2 / 3));
    let [query, list] = Layout::vertical([Constraint::Length(3), Constraint::Min(3)]).areas(area);
    text_box(f, query, " Buffer task number ", &TextInput::new(&n.digits), true, false);
    let items = found.iter().map(|(i, t)| {
        let name = t.name.replace('\n', " ");
        Line::from(vec![
            format!("{:>2}  ", i + 1).fg(Color::Yellow),
            format!("{}  ", t.code()).fg(ACCENT),
            name.into(),
        ])
    });
    let mut state = ListState::default().with_selected(Some(n.sel));
    let list_widget = List::new(items).highlight_style(selected()).block(block("", false));
    f.render_stateful_widget(list_widget, list, &mut state);
}

fn login(f: &mut Frame, l: &Login) {
    let area = popup(f, 56, 11);
    let b = block(" IT-Enterprise login ", true);
    let inner = b.inner(area);
    f.render_widget(b, area);
    let [user, pass, note] =
        Layout::vertical([Constraint::Length(3), Constraint::Length(3), Constraint::Min(2)]).areas(inner);
    text_box(f, user, " Login ", &l.boxes[0], l.focus == 0, false);
    text_box(f, pass, " Password ", &l.boxes[1], l.focus == 1, true);
    let text = match (&l.error, l.busy) {
        (_, true) => "Logging in…".fg(ACCENT),
        (Some(e), _) => e.as_str().red(),
        _ => "Tab next · Enter log in · Esc quit".fg(DIM),
    };
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), note);
}

fn help(f: &mut Frame) {
    const KEYS: &[(&str, &str)] = &[
        ("Alt+1  Alt+2  Tab", "buffer / time log"),
        ("1, 11…  Ctrl+Alt+1…9", "assign the buffer task with that number"),
        ("Ctrl+Enter  F5  S", "send changes to the server"),
        ("r", "reload from the server"),
        ("j k  g G", "move between entries"),
        ("h l  0 $", "previous / next day, first / last day"),
        ("H L  n", "previous / next month, today"),
        ("a", "add an entry in the first gap, or after the last one"),
        ("i  Enter", "edit description and time"),
        ("Space", "start or stop recording"),
        ("+ -", "end 5 minutes later or earlier"),
        ("[ ]", "previous / next day with less than 8 hours"),
        ("t", "search for a task"),
        ("Alt+1, then a", "add a task to the buffer"),
        ("m", "who pays: customer or us (А)"),
        ("w", "change place of work"),
        ("s", "put the task's comment at the start of the text"),
        ("v", "select several entries for t 1-9 m w s y p d + -"),
        ("y p", "copy, paste (same time if free)"),
        ("d  u", "delete, undo"),
        ("+ ~ - !", "new, changed, deleted, needs attention"),
        ("q  Ctrl+Q", "quit, unsent entries are kept"),
    ];
    let area = popup(f, 76, KEYS.len() as u16 + 2);
    let rows = KEYS.iter().map(|(k, v)| Row::new([Cell::from(*k).fg(ACCENT), Cell::from(*v)]));
    let table = Table::new(rows, [Constraint::Length(21), Constraint::Min(20)]);
    f.render_widget(table.block(block(" Keys ", true)), area);
}

fn hours(m: u32) -> String {
    format!("{}:{:02}", m / 60, m % 60)
}
