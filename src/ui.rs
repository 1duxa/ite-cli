//! Drawing. Reads the application state, never changes it.

use chrono::{Datelike, Local, NaiveDate, Weekday};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Cell, Clear, List, ListState, Paragraph, Row, Table, TableState, Wrap},
};

use crate::{
    app::{App, Edit, Login, Mode, PLACES, Page, Pane, Picker, Sync, Target, day_index},
    input::TextInput,
    model::{DESC_MAX, Entry, Status, Task, WE_PAY, desc_len, hhmm, last_day, same_month},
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
    match app.page {
        Page::Tasks => tasks(f, app, body),
        Page::Track => {
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(27), Constraint::Min(40)]).areas(body);
            buffer(f, app, left);
            log(f, app, right);
        }
    }
    footer(f, app, foot);
    match &app.mode {
        Mode::Picker(p) => picker(f, app, p),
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
    let tab = |name: &'static str, page| {
        let style = if app.page == page { Style::new().bg(ACCENT).fg(Color::Black).bold() } else { Style::new().fg(DIM) };
        Span::styled(name, style)
    };
    let left = Line::from(vec![
        tab(" 1 Tasks ", Page::Tasks),
        " ".into(),
        tab(" 2 Track ", Page::Track),
        format!("  {}", app.day.format("%B %Y")).bold(),
    ]);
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
    let right = Line::from(vec![net, format!("{} ", app.user).fg(DIM), sync]).right_aligned();
    let [l, r] = Layout::horizontal([Constraint::Min(0), Constraint::Length(right.width() as u16)]).areas(area);
    f.render_widget(left, l);
    f.render_widget(right, r);
}

fn footer(f: &mut Frame, app: &App, area: Rect) {
    let hint = match (&app.mode, app.page, app.pane) {
        (Mode::Edit(_), ..) => "Tab/↑↓ next box · +/- 15 min in a time box · Alt+Enter new line · Enter/Esc done",
        (Mode::Picker(_), ..) => "type to search · ↑↓ choose · Enter pick · Esc close",
        (Mode::Filter, ..) => "type to search · Enter keep · Esc clear",
        (_, Page::Tasks, _) => "j/k move · / search · Space add to or remove from buffer · 1-9 put in slot · r refresh · ? help",
        (_, _, Pane::Buffer) => "j/k move · Enter assign to entry · t pick task · J/K reorder · d remove · Alt+2 log · ? help",
        _ => "j/k entry · h/l day · a add · i edit · t task · 1-9 from buffer · m who pays · d delete · u undo · y/p copy · ? help",
    };
    let msg = match &app.msg {
        Some((s, true)) => s.as_str().red(),
        Some((s, false)) => s.as_str().fg(ACCENT),
        None => "".into(),
    };
    f.render_widget(Paragraph::new(vec![msg.into(), hint.fg(DIM).into()]), area);
}

fn tasks(f: &mut Frame, app: &App, area: Rect) {
    let [search, list, detail] =
        Layout::vertical([Constraint::Length(3), Constraint::Min(4), Constraint::Length(5)]).areas(area);
    text_box(f, search, " Search ", &app.filter, matches!(app.mode, Mode::Filter), false);

    let found = app.find_tasks(&app.filter.text(), false);
    let at = app.task_sel.min(found.len().saturating_sub(1));
    let rows = found.iter().map(|t| {
        let slot = app.state.buffer.iter().position(|b| b.as_ref().is_some_and(|b| b.kpld == t.kpld));
        Row::new([
            Cell::from(slot.map(|n| (n + 1).to_string()).unwrap_or_default()).fg(Color::Yellow),
            Cell::from(t.kpld.to_string()).fg(ACCENT),
            Cell::from(t.obj.clone()).fg(Color::Green),
            Cell::from(t.kzaj.clone()),
            Cell::from(t.name.replace('\n', " ")),
        ])
    });
    // Columns as wide as their longest value.
    let fit = |head: &str, get: fn(&Task) -> usize| {
        let widest = found.iter().map(|t| get(t)).max().unwrap_or(0);
        Constraint::Length(widest.max(head.len()).min(24) as u16)
    };
    let widths = [
        Constraint::Length(1),
        fit("Code", |t| t.kpld.to_string().len()),
        fit("Object", |t| t.obj.chars().count()),
        fit("Order", |t| t.kzaj.chars().count()),
        Constraint::Min(10),
    ];
    let table = Table::new(rows, widths)
        .header(Row::new(["#", "Code", "Object", "Order", "Description"]).fg(DIM))
        .column_spacing(2)
        .row_highlight_style(selected())
        .block(block(format!(" Tasks ({}) ", found.len()), matches!(app.mode, Mode::Normal)));
    let mut state = TableState::new().with_selected((!found.is_empty()).then_some(at));
    f.render_stateful_widget(table, list, &mut state);

    if let Some(t) = found.get(at) {
        let text = Paragraph::new(format!("{}\n{}", t.name, t.comment)).wrap(Wrap { trim: true });
        f.render_widget(text.block(block(format!(" {} ", t.code()), false)), detail);
    }
}

fn buffer(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.pane == Pane::Buffer && matches!(app.mode, Mode::Normal);
    let b = block(" Buffer · Alt+1 ", focused);
    let two_lines = b.inner(area).height >= 18;
    let items = app.state.buffer.iter().enumerate().map(|(i, t)| {
        let n = format!("{} ", i + 1).fg(Color::Yellow);
        match t {
            None => vec![Line::from(vec![n, "·".fg(DIM)])],
            Some(t) => {
                let name = t.name.replace('\n', " ");
                if two_lines {
                    vec![vec![n, t.code().fg(ACCENT)].into(), format!("  {name}").into()]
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
    f.render_widget(Line::from(head), title);

    if entries.is_empty() {
        f.render_widget("No entries, press a to add one".fg(DIM), table);
    }
    let rows = entries.iter().map(|e| {
        let (mark, color) = mark(e);
        let task = if e.cur.kpld == 0 { "no task".red() } else { e.cur.kpld.to_string().fg(ACCENT) };
        let desc = e.cur.desc.replace('\n', " ");
        let desc = if desc.is_empty() { "…".fg(DIM) } else { desc.into() };
        let row = Row::new([
            Cell::from(mark.fg(color)),
            Cell::from(format!("{}–{}", hhmm(e.cur.from), hhmm(e.cur.to))),
            Cell::from(hours(e.cur.minutes())).fg(DIM),
            Cell::from(task),
            Cell::from(e.cur.kitt.clone().unwrap_or_default()).fg(Color::Yellow),
            Cell::from(desc),
        ]);
        if e.deleted { row.crossed_out().fg(DIM) } else { row }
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
        let hours_style = if dirty { style.fg(Color::Yellow) } else { style.fg(Color::Green) };
        let sum = if total == 0 && !dirty { "·".into() } else { hours(total) };
        for (line, text, mut style) in [
            (0, day.format("%a").to_string(), style),
            (1, day.format("%-d").to_string(), style),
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
        lines.push(Line::from("No task: 1-9 from the buffer, t to search".red()));
    } else {
        lines.push(Line::from(vec![
            format!("{} {} {}  ", e.cur.kpld, e.cur.obj, e.cur.kzaj).fg(ACCENT),
            app.state.task(e.cur.kpld).map_or("", |t| &t.name).replace('\n', " ").into(),
        ]));
    }
    lines.push(match &e.error {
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
    let title = match p.target {
        Target::Entry(_) => " Task for this entry ",
        Target::Slot(_) => " Task for this buffer slot ",
    };
    text_box(f, query, title, &p.query, true, false);
    let found = app.find_tasks(&p.query.text(), true);
    let items = found.iter().map(|t| {
        Line::from(vec![format!("{}  ", t.code()).fg(ACCENT), t.name.replace('\n', " ").into()])
    });
    let mut state = ListState::default()
        .with_selected((!found.is_empty()).then(|| p.sel.min(found.len() - 1)));
    let b = block(format!(" {} found ", found.len()), false);
    f.render_stateful_widget(List::new(items).highlight_style(selected()).block(b), list, &mut state);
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
        ("Ctrl+1  F1", "tasks page"),
        ("Ctrl+2  F2", "tracking page"),
        ("Alt+1  Alt+2  Tab", "buffer / time log"),
        ("Ctrl+Alt+1…9  1…9", "assign that buffer task to the entry"),
        ("Ctrl+Enter  F5  S", "send changes to the server"),
        ("r", "reload from the server"),
        ("", ""),
        ("j k  g G", "move between entries"),
        ("h l  0 $", "previous / next day, first / last day"),
        ("H L  n", "previous / next month, today"),
        ("a", "add an entry after the last one"),
        ("i  Enter", "edit description and time"),
        ("t", "search for a task"),
        ("m", "who pays: customer or us (А)"),
        ("w", "change place of work"),
        ("y p", "copy and paste an entry"),
        ("d  u", "delete, undo"),
        ("", ""),
        ("+ ~ - !", "new, changed, deleted, needs attention"),
        ("q  Ctrl+Q", "quit, unsent entries are kept"),
    ];
    let area = popup(f, 66, KEYS.len() as u16 + 2);
    let rows = KEYS.iter().map(|(k, v)| Row::new([Cell::from(*k).fg(ACCENT), Cell::from(*v)]));
    let table = Table::new(rows, [Constraint::Length(20), Constraint::Min(20)]);
    f.render_widget(table.block(block(" Keys ", true)), area);
}

fn hours(m: u32) -> String {
    format!("{}:{:02}", m / 60, m % 60)
}
