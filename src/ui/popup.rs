use ratatui::{
    prelude::*,
    widgets::{Block, BorderType, Padding, Paragraph, Wrap},
};

use crate::{
    app::App,
    files,
    picker::{Item, Kind, Picker, POPUP_FRAMES},
    provider,
};

use super::{
    anim,
    theme::{ease, fg, flow, flowing, lerp, spinner, AI, DIM, ERR, FG, HEAD, WHITE},
};

pub fn draw(f: &mut Frame, app: &App) {
    editor_popup(f, app);
    key_popup(f, app);
    browser_popup(f, app);
    picker_popup(f, app);
    approval_popup(f, app);
}

fn approval_popup(f: &mut Frame, app: &App) {
    let Some(pending) = &app.approval else { return };
    let area = centered(f.area(), 88, 12);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(ERR))
        .style(Style::new().fg(FG))
        .padding(Padding::horizontal(1))
        .title(Line::from(vec![Span::raw(" "), Span::styled("Izinkan tool?", fg(ERR)), Span::raw(" ")]))
        .title_bottom(Span::styled(" y / enter izinkan · n / esc tolak ", fg(DIM)));
    let inner = block.inner(area);
    anim::frost(f, area, 0.9);
    f.render_widget(block, area);
    let mut lines = vec![Line::from(Span::styled(pending.label.clone(), fg(HEAD)))];
    lines.extend(pending.detail.lines().map(|line| Line::from(Span::styled(line.to_string(), fg(FG)))));
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

/// Browser file: folder aktif di judul, daftar isi dengan ukuran; dibuka hanya atas perintah user.
fn browser_popup(f: &mut Frame, app: &App) {
    let Some(browser) = &app.browser else { return };
    let height = lerp(6, 22, ease(browser.age, POPUP_FRAMES));
    let area = centered(f.area(), 84, height);

    let path = browser.dir.display().to_string();
    let shown = if path.chars().count() > 46 {
        let tail: String = path.chars().rev().take(45).collect::<Vec<char>>().into_iter().rev().collect();
        format!("…{tail}")
    } else {
        path
    };
    let mut head = vec![Span::raw(" ")];
    head.extend(flowing("File", app.tick));
    head.push(Span::raw(" "));
    head.extend(anim::slashes(5, app.tick));
    head.push(Span::styled(format!(" {shown} "), fg(DIM)));
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(flow(0.3, app.tick)))
        .style(Style::new().fg(FG))
        .padding(Padding::horizontal(1))
        .title(Line::from(head))
        .title_bottom(Span::styled(" enter buka/lampirkan · tab lampirkan · ← naik · esc tutup ", fg(DIM)));
    let inner = block.inner(area);
    anim::frost(f, area, 0.72);
    f.render_widget(block, area);
    if inner.width < 12 || inner.height == 0 {
        return;
    }

    let width = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    if let Some(error) = &browser.error {
        lines.push(Line::from(Span::styled(error.clone(), fg(ERR))));
    }
    if !browser.filter.is_empty() {
        lines.push(Line::from(Span::styled(format!("› {}", browser.filter), fg(HEAD))));
    }
    let rows = (inner.height as usize).saturating_sub(lines.len());
    let items = browser.visible();
    let top = (browser.selected + 1).saturating_sub(rows);
    if items.is_empty() {
        lines.push(Line::from(Span::styled("(kosong)", fg(DIM))));
    }
    for (i, entry) in items.iter().enumerate().skip(top).take(rows) {
        let size = if entry.is_dir { String::new() } else { files::human_size(entry.size) };
        let room = width.saturating_sub(size.chars().count() + 1);
        let marker = if entry.is_dir { "▸ " } else { "  " };
        let slash = if entry.is_dir { "/" } else { "" };
        let mut text: String = format!("{marker}{}{slash}", entry.name).chars().take(room).collect();
        let pad = width.saturating_sub(text.chars().count() + size.chars().count());
        text.push_str(&" ".repeat(pad));
        text.push_str(&size);
        let style = if i == browser.selected {
            Style::new().fg(WHITE).bg(AI).add_modifier(Modifier::BOLD)
        } else if entry.is_dir {
            fg(HEAD)
        } else {
            fg(FG)
        };
        lines.push(Line::from(Span::styled(text, style)));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

/// Dialog isi API key: input bertopeng (•), Enter simpan, Esc balik ke daftar provider.
fn key_popup(f: &mut Frame, app: &App) {
    let Some(entry) = &app.keyentry else { return };
    let p = &provider::ALL[entry.provider];
    let height = lerp(5, 9, ease(entry.age, POPUP_FRAMES));
    let area = centered(f.area(), 64, height);

    let mut head = vec![Span::raw(" ")];
    head.extend(flowing(&format!("Hubungkan {}", p.name), app.tick));
    head.push(Span::raw(" "));
    head.extend(anim::slashes(8, app.tick));
    head.push(Span::raw(" "));
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(flow(0.3, app.tick)))
        .style(Style::new().fg(FG))
        .padding(Padding::horizontal(1))
        .title(Line::from(head))
        .title_bottom(Span::styled(" enter simpan · ctrl+u hapus · esc balik ", fg(DIM)));
    let inner = block.inner(area);
    anim::frost(f, area, 0.72);
    f.render_widget(block, area);
    if inner.width < 6 || inner.height < 3 {
        return;
    }

    let hint = format!("atau set {} di environment", p.requirement());
    f.render_widget(Paragraph::new(Span::styled(hint, fg(DIM))), Rect::new(inner.x, inner.y, inner.width, 1));

    let input_area = Rect::new(inner.x, inner.y + 2, inner.width, 1);
    anim::tint(f, input_area, FG, 0.10);
    let (visible, col) = entry.input.window((inner.width as usize).saturating_sub(2));
    let shown = if entry.input.is_empty() {
        Span::styled("API key", fg(DIM))
    } else {
        Span::styled("•".repeat(visible.chars().count()), fg(FG))
    };
    f.render_widget(Paragraph::new(Line::from(vec![Span::raw(" "), shown])), input_area);

    if inner.height >= 5 {
        if let Some(error) = &entry.error {
            let rect = Rect::new(inner.x, inner.y + 4, inner.width, 1);
            f.render_widget(Paragraph::new(Span::styled(error.clone(), fg(ERR))), rect);
        }
    }
    f.set_cursor_position((input_area.x + 1 + col as u16, input_area.y));
}

/// Popup edit system prompt: teks banyak baris dengan kursor.
fn editor_popup(f: &mut Frame, app: &App) {
    let Some(editor) = &app.editor else { return };
    let height = lerp(5, 20, ease(editor.age, POPUP_FRAMES));
    let area = centered(f.area(), 76, height);

    let mut head = vec![Span::raw(" ")];
    head.extend(flowing("System prompt", app.tick));
    head.push(Span::raw(" "));
    head.extend(anim::slashes(8, app.tick));
    head.push(Span::raw(" "));
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(flow(0.3, app.tick)))
        .style(Style::new().fg(FG))
        .padding(Padding::horizontal(1))
        .title(Line::from(head))
        .title_bottom(Span::styled(" ctrl+s simpan · ctrl+r bawaan · ctrl+u kosong · esc batal ", fg(DIM)));
    let inner = block.inner(area);
    anim::frost(f, area, 0.72);
    f.render_widget(block, area);
    if inner.width < 2 || inner.height == 0 {
        return;
    }

    let (rows, cx, cy) = editor.layout(inner.width as usize);
    let visible = inner.height as usize;
    let top = (cy + 1).saturating_sub(visible);
    let lines: Vec<Line> = rows
        .into_iter()
        .skip(top)
        .take(visible)
        .map(|row| Line::from(Span::styled(row, fg(FG))))
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
    f.set_cursor_position((inner.x + cx as u16, inner.y + (cy - top) as u16));
}

fn picker_popup(f: &mut Frame, app: &App) {
    let Some(picker) = &app.picker else { return };
    // Popup "tumbuh" dari kotak kecil ke ukuran penuh.
    let height = lerp(5, 24, ease(picker.age, POPUP_FRAMES));
    let area = centered(f.area(), 76, height);

    let title = match picker.kind {
        Kind::Provider => format!("Provider ({})", picker.items.len()),
        Kind::Model => format!("Model · {} ({})", app.cfg.current().name, picker.items.len()),
        Kind::Connect => format!("Hubungkan provider ({})", picker.items.len()),
        Kind::Command => format!("Perintah ({})", picker.items.len()),
    };
    // Judul ala Crush: teks gradien lalu ╱╱╱╱.
    let mut head = vec![Span::raw(" ")];
    head.extend(flowing(&title, app.tick));
    head.push(Span::raw(" "));
    head.extend(anim::slashes(8, app.tick));
    head.push(Span::raw(" "));
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(flow(0.3, app.tick)))
        .style(Style::new().fg(FG))
        .padding(Padding::horizontal(1))
        .title(Line::from(head))
        .title_bottom(Span::styled(" ↑↓ pilih · Enter ok · Esc tutup ", fg(DIM)));
    let inner = block.inner(area);
    anim::frost(f, area, 0.72);
    f.render_widget(block, area);

    let visible = picker.visible();
    let rows = (inner.height as usize).saturating_sub(2);
    let top = (picker.selected + 1).saturating_sub(rows);

    let mut lines = vec![
        search_line(picker, app.tick),
        Line::from(Span::styled("─".repeat(inner.width as usize), fg(DIM))),
    ];
    if visible.is_empty() {
        lines.push(empty_line(picker));
    }
    lines.extend(
        visible
            .iter()
            .enumerate()
            .skip(top)
            .take(rows)
            .map(|(i, item)| item_line(item, i == picker.selected)),
    );
    f.render_widget(Paragraph::new(lines), inner);
}

fn centered(screen: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(screen.width.saturating_sub(2));
    let h = height.min(screen.height.saturating_sub(2));
    Rect::new(screen.x + (screen.width - w) / 2, screen.y + (screen.height - h) / 2, w, h)
}

fn search_line(picker: &Picker, tick: usize) -> Line<'static> {
    let query = if picker.filter.is_empty() {
        Span::styled("ketik buat nyaring…", fg(DIM))
    } else {
        Span::styled(picker.filter.clone(), fg(FG))
    };
    let mut spans = vec![Span::styled("⌕ ", fg(HEAD)), query];
    if picker.loading {
        spans.push(Span::styled(format!("  {} ngambil daftar…", spinner(tick)), fg(DIM)));
    }
    Line::from(spans)
}

fn empty_line(picker: &Picker) -> Line<'static> {
    let query = picker.filter.trim();
    let text = if picker.kind == Kind::Model && !query.is_empty() {
        format!("Enter: pakai \"{query}\" secara manual")
    } else {
        "nggak ada yang cocok".to_string()
    };
    Line::from(Span::styled(text, fg(DIM)))
}

fn item_line(item: &Item, selected: bool) -> Line<'static> {
    let style = if selected { Style::new().fg(WHITE).bg(AI).add_modifier(Modifier::BOLD) } else { fg(FG) };
    let mut spans = vec![
        Span::styled(if selected { "▸ " } else { "  " }, style),
        Span::styled(item.label.clone(), style),
    ];
    if !item.hint.is_empty() {
        spans.push(Span::styled(format!("  {}", item.hint), fg(DIM)));
    }
    if item.current {
        spans.push(Span::styled("  ✓", fg(HEAD)));
    }
    Line::from(spans)
}
