use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, List, ListState, Paragraph, Wrap},
};

use crate::{
    config::{Config, DEFAULT_TAG, PATH, Server, validate_address},
    docker::{CLIENT_IMAGE, Docker},
};

#[derive(Clone, Copy)]
enum Field {
    Servers,
    Tags,
}

enum Edit {
    Add,
    Address(usize),
    Tag,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ExitChoice {
    Save,
    Discard,
}

struct Editor {
    config: Config,
    tags: Vec<String>,
    selected_tag: usize,
    field: Field,
    servers: ListState,
    tag_list: ListState,
    edit: Option<Edit>,
    input: String,
    cursor: usize,
    message: String,
    exit_choice: Option<ExitChoice>,
}

pub fn configure() -> Result<()> {
    let docker = Docker::default();
    let (mut config, exists) = Config::load()?;
    let saved_config = config.clone();
    let mut message = String::new();
    let discovery = (|| {
        if !exists {
            config.add_local_default(&docker)?;
        }
        let mut tags = docker.server_image_tags()?;
        tags.extend(docker.image_tags(CLIENT_IMAGE)?);
        tags.sort();
        tags.dedup();
        tags.retain(|tag| tag != DEFAULT_TAG);
        Ok::<_, anyhow::Error>(tags)
    })();
    let mut tags = discovery.unwrap_or_else(|error| {
        message = format!("Docker image discovery failed: {error:#}");
        Vec::new()
    });
    tags.insert(0, DEFAULT_TAG.into());
    let selected_tag = tags
        .iter()
        .position(|tag| tag == &config.tag)
        .unwrap_or(tags.len());
    let mut editor = Editor {
        config,
        tags,
        selected_tag,
        field: Field::Servers,
        servers: ListState::default().with_selected(Some(0)),
        tag_list: ListState::default().with_selected(Some(selected_tag)),
        edit: None,
        input: String::new(),
        cursor: 0,
        message,
        exit_choice: None,
    };
    let mut terminal = ratatui::try_init()?;
    let result = (|| -> Result<bool> {
        loop {
            terminal.draw(|frame| editor.draw(frame))?;
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }

            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                return Ok(false);
            }
            if let Some(choice) = editor.exit_choice {
                match key.code {
                    KeyCode::Left => editor.exit_choice = Some(ExitChoice::Save),
                    KeyCode::Right => editor.exit_choice = Some(ExitChoice::Discard),
                    KeyCode::Tab | KeyCode::BackTab => {
                        editor.exit_choice = Some(match choice {
                            ExitChoice::Save => ExitChoice::Discard,
                            ExitChoice::Discard => ExitChoice::Save,
                        });
                    }
                    KeyCode::Enter => {
                        if choice == ExitChoice::Discard {
                            return Ok(false);
                        }
                        editor.exit_choice = None;
                        if editor.save() {
                            return Ok(true);
                        }
                    }
                    KeyCode::Esc => editor.exit_choice = None,
                    _ => {}
                }
                continue;
            }
            if editor.edit.is_some() {
                editor.edit_key(key.code);
                continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if editor.config == saved_config {
                        return Ok(false);
                    }
                    editor.exit_choice = Some(ExitChoice::Discard);
                }
                KeyCode::F(2) => {
                    if editor.save() {
                        return Ok(true);
                    }
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    editor.field = match editor.field {
                        Field::Servers => Field::Tags,
                        Field::Tags => Field::Servers,
                    };
                }
                direction @ (KeyCode::Up | KeyCode::Down) => {
                    let (list, last) = match editor.field {
                        Field::Servers => (
                            &mut editor.servers,
                            editor.config.servers.len().saturating_sub(1),
                        ),
                        Field::Tags => (&mut editor.tag_list, editor.tags.len()),
                    };
                    let index = list.selected().unwrap_or_default();
                    list.select(Some(if direction == KeyCode::Up {
                        index.saturating_sub(1)
                    } else {
                        (index + 1).min(last)
                    }));
                }
                key => editor.select(key),
            }
        }
    })();
    let restored = ratatui::try_restore();
    let saved = result?;
    restored?;
    if saved {
        println!("Saved {PATH}.");
    }
    Ok(())
}

impl Editor {
    fn save(&mut self) -> bool {
        match self.config.save() {
            Ok(()) => true,
            Err(error) => {
                self.message = format!("{error:#}");
                false
            }
        }
    }

    fn select(&mut self, key: KeyCode) {
        match self.field {
            Field::Servers => {
                let index = self.servers.selected().unwrap_or_default();
                match key {
                    KeyCode::Char('a') => self.start_edit(Edit::Add, String::new()),
                    KeyCode::Char(' ') => {
                        if let Some(server) = self.config.servers.get_mut(index) {
                            server.enabled = !server.enabled;
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(server) = self.config.servers.get(index) {
                            self.start_edit(Edit::Address(index), server.address.clone());
                        }
                    }
                    KeyCode::Delete if index < self.config.servers.len() => {
                        self.config.servers.remove(index);
                        self.servers
                            .select(Some(index.min(self.config.servers.len().saturating_sub(1))));
                    }
                    _ => {}
                }
            }
            Field::Tags => {
                if matches!(key, KeyCode::Enter | KeyCode::Char(' ')) {
                    let index = self.tag_list.selected().unwrap_or_default();
                    if let Some(tag) = self.tags.get(index) {
                        self.config.tag.clone_from(tag);
                        self.selected_tag = index;
                        self.message.clear();
                    } else {
                        let current = if self.selected_tag == self.tags.len() {
                            self.config.tag.clone()
                        } else {
                            String::new()
                        };
                        self.start_edit(Edit::Tag, current);
                    }
                }
            }
        }
    }

    fn start_edit(&mut self, edit: Edit, value: String) {
        self.edit = Some(edit);
        self.cursor = value.len();
        self.input = value;
        self.message.clear();
    }

    fn edit_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Esc => {
                self.edit = None;
                self.message.clear();
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.input.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.input.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.input.len() => {
                self.input.remove(self.cursor);
            }
            KeyCode::Char(ch) if ch.is_ascii_graphic() => {
                self.input.insert(self.cursor, ch);
                self.cursor += 1;
            }
            KeyCode::Enter => match self.accept_edit() {
                Ok(()) => {
                    self.edit = None;
                    self.message.clear();
                }
                Err(error) => self.message = format!("{error:#}"),
            },
            _ => {}
        }
    }

    fn accept_edit(&mut self) -> Result<()> {
        match self.edit.as_ref().expect("editing a field") {
            Edit::Add => {
                validate_address(&self.input)?;
                self.servers.select(Some(self.config.servers.len()));
                self.config.servers.push(Server {
                    address: self.input.clone(),
                    enabled: true,
                });
            }
            Edit::Address(index) => {
                validate_address(&self.input)?;
                self.config.servers[*index].address.clone_from(&self.input);
            }
            Edit::Tag => {
                let candidate = Config {
                    tag: self.input.clone(),
                    servers: Vec::new(),
                };
                candidate.validate()?;
                self.config.tag = candidate.tag;
                self.selected_tag = self
                    .tags
                    .iter()
                    .position(|tag| tag == &self.config.tag)
                    .unwrap_or(self.tags.len());
                self.tag_list.select(Some(self.selected_tag));
            }
        }
        Ok(())
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [servers, tags, input, footer] = Layout::vertical([
            Constraint::Percentage(50),
            Constraint::Min(3),
            Constraint::Length(3),
            Constraint::Length(4),
        ])
        .areas(frame.area());
        let rows = self.config.servers.iter().map(|server| {
            format!(
                "[{}] {}",
                if server.enabled { "x" } else { " " },
                server.address
            )
        });
        let highlight = Style::default().add_modifier(Modifier::REVERSED);
        let mut server_list =
            List::new(rows).block(Block::bordered().title("Lupine servers (host:port)"));
        if matches!(self.field, Field::Servers) {
            server_list = server_list.highlight_style(highlight);
        }
        frame.render_stateful_widget(server_list, servers, &mut self.servers);
        let custom = if self.selected_tag == self.tags.len() {
            format!("Custom: {}", self.config.tag)
        } else {
            "Custom...".into()
        };
        let rows = self
            .tags
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(custom.as_str()))
            .enumerate()
            .map(|(index, tag)| {
                format!(
                    "({}) {tag}",
                    if index == self.selected_tag { "*" } else { " " }
                )
            });
        let mut tag_list = List::new(rows).block(Block::bordered().title("Lupine image tag"));
        if matches!(self.field, Field::Tags) {
            tag_list = tag_list.highlight_style(highlight);
        }
        frame.render_stateful_widget(tag_list, tags, &mut self.tag_list);
        if let Some(choice) = self.exit_choice {
            let button = |label, option| {
                Span::styled(
                    label,
                    if choice == option {
                        highlight
                    } else {
                        Style::default()
                    },
                )
            };
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(vec![
                        button(" Save ", ExitChoice::Save),
                        Span::raw("  "),
                        button(" Don't save ", ExitChoice::Discard),
                    ]),
                    Line::from("←/→ Choose  Enter Confirm  Esc Back"),
                ])
                .block(Block::bordered().title("Save changes before quitting?")),
                footer,
            );
            return;
        }
        let help = if let Some(edit) = &self.edit {
            let title = match edit {
                Edit::Add | Edit::Address(_) => "Server address",
                Edit::Tag => "Custom image tag",
            };
            let width = usize::from(input.width.saturating_sub(2));
            let start = self.cursor.saturating_sub(width.saturating_sub(1));
            frame.render_widget(
                Paragraph::new(&self.input[start..]).block(Block::bordered().title(title)),
                input,
            );
            if width > 0 && input.height > 2 {
                frame
                    .set_cursor_position((input.x + 1 + (self.cursor - start) as u16, input.y + 1));
            }
            "Enter Apply  Esc Cancel"
        } else {
            "Tab Switch pane  ↑↓ Select  Space Toggle/Choose  Enter Edit/Choose\nA Add server  Del Remove server  F2 Save  Esc Quit"
        };
        frame.render_widget(
            Paragraph::new(format!("{help}\n{}", self.message)).wrap(Wrap { trim: false }),
            footer,
        );
    }
}
