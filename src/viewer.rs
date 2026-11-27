//! F3 and F4: a viewer or an editor over the whole screen, as in Far: a status bar at the top, the
//! key bar at the bottom. Text is fresh, read-only (`fresh_view`); pictures (and
//! what else Som plays) are shown through SRP when farsh runs in Som; a binary
//! file is an error, not a hex view. F4 is the same screen with the session
//! editable; F6 switches between the two, as in Far.

use std::path::Path;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use crossterm::style::Color;

use crate::fresh_view::EditorView;
use crate::grid::Grid;

// Far's viewer: light cyan on blue, the title bar black on cyan
#[allow(non_snake_case)]
fn BG() -> Color {
    crate::colors::bg("Viewer.Text")
}
#[allow(non_snake_case)]
fn FG() -> Color {
    crate::colors::fg("Viewer.Text")
}
#[allow(non_snake_case)]
fn BAR_FG() -> Color {
    crate::colors::fg("Viewer.Status")
}
#[allow(non_snake_case)]
fn BAR_BG() -> Color {
    crate::colors::bg("Viewer.Status")
}

pub struct Viewer {
    name: String,
    /// The text, in fresh (read-only, or editable: `edit`).
    editor: Option<EditorView>,
    /// The mouse selected text (a drag): letting go of the button copies it.
    dragged: bool,
    /// The failure of the transfer to Som was shown in a dialog.
    reported: bool,
    /// F4: the text can be changed (F2 saves).
    edit: bool,
    /// The file's size, for the status bar.
    size: u64,
    /// Rows of the space for a document on the last screen painted (it is scrolled by rows).
    page: usize,
    /// The placement of a file Som shows (SRP), instead of text.
    media: Option<crate::srp::Media>,
    /// The first row of a document's cells that is on the screen (a document is scrolled by its rows).
    media_top: usize,
    /// Scroll to the end of a document when it is next drawn (its rows are known then).
    media_end: bool,
    path: std::path::PathBuf,
    streams: crate::srp::Streams,
    /// `a` or `s` was pressed: the next digit is a stream number (when the
    /// video's streams cannot be listed).
    stream_key: Option<char>,
    /// The video's streams, read on the first `a` or `s` (`None` inside: they
    /// cannot be listed here).
    stream_list: Option<Option<crate::srp::streams::StreamList>>,
    /// What the last `a` or `s` chose, for the status line.
    stream_note: Option<String>,
    /// The search parameters of the active match in this editor.
    last_search: Option<SearchParams>,
}

/// Parameters of the editor's F7 search dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchParams {
    pub text: String,
    pub case_sensitive: bool,
    pub whole_words: bool,
    pub regex: bool,
    /// Far's `Fuzzy search`: ligatures, accents and the like do not matter.
    pub fuzzy: bool,
}

impl SearchParams {
    pub fn from_values(values: &crate::dialog::Values) -> Self {
        Self {
            text: values.text("text"),
            case_sensitive: values.checked("case"),
            whole_words: values.checked("words"),
            regex: values.checked("regex"),
            fuzzy: values.checked("fuzzy"),
        }
    }

    /// `Err` when the search cannot be made: a regular expression that does
    /// not compile.
    fn matcher(&self) -> Result<Matcher, String> {
        Matcher::new(self)
    }
}

/// How a search finds its matches: fresh's regular expression (the text
/// itself when `regex` is off), or Far's fuzzy one.
enum Matcher {
    Regex(fresh::model::buffer::SearchQuery),
    Fuzzy { needle: String, lower: bool, whole_words: bool },
}

impl Matcher {
    /// Regular expressions win over the fuzzy search, as in Far (its check
    /// box is grey while they are on).
    fn new(params: &SearchParams) -> Result<Self, String> {
        if params.fuzzy && !params.regex {
            let (mut needle, lower) = (String::new(), !params.case_sensitive);
            for c in params.text.chars() {
                fold_char(c, lower, &mut needle);
            }
            return Ok(Self::Fuzzy { needle, lower, whole_words: params.whole_words });
        }
        fresh::model::buffer::SearchQuery::new(&params.text, params.regex, params.whole_words, params.case_sensitive).map(Self::Regex).map_err(|e| e.to_string())
    }

    /// How far before a place a match of this search can begin.
    fn overlap(&self) -> usize {
        match self {
            Self::Regex(query) => query.overlap,
            Self::Fuzzy { needle, .. } => needle.chars().count() * 4 + 4,
        }
    }

    /// Up to `limit` matches within `from..to` of the buffer, each after the
    /// end of the one before it; `Err` when the buffer cannot be read.
    fn find(&self, state: &mut fresh::state::EditorState, from: usize, to: usize, limit: usize) -> Result<Vec<(usize, usize)>, String> {
        match self {
            Self::Regex(query) => state.buffer.find_regex_matches(query, from..to, limit).map_err(|e| e.to_string()),
            Self::Fuzzy { needle, lower, whole_words } => Ok(fuzzy_matches(state, needle, *lower, *whole_words, from, to, limit)),
        }
    }
}

/// Far's fuzzy search (`fuzzy_searcher_impl`): the text and the needle are
/// brought to the same form, ligatures opened (`ﬁ` is `fi`), the marks
/// dropped (`é` is `e`), fullwidth digits and the like folded, lowercase
/// unless the case matters, and compared as plain text.
fn fold_char(c: char, lower: bool, out: &mut String) {
    use unicode_general_category::{get_general_category, GeneralCategory as C};
    use unicode_normalization::UnicodeNormalization;
    for d in c.nfkd() {
        if matches!(get_general_category(d), C::NonspacingMark | C::EnclosingMark) {
            continue;
        }
        if lower {
            out.extend(d.to_lowercase());
        } else {
            out.push(d);
        }
    }
}

/// [`Matcher::find`] of the fuzzy search, a chunk of the buffer at a time.
fn fuzzy_matches(state: &mut fresh::state::EditorState, needle: &str, lower: bool, whole_words: bool, from: usize, to: usize, limit: usize) -> Vec<(usize, usize)> {
    use fresh::model::buffer::LOAD_CHUNK_SIZE;
    let mut found = Vec::new();
    if needle.is_empty() || limit == 0 {
        return found;
    }
    let overlap = needle.chars().count() * 4 + 4;
    // Where the current chunk begins: a match may begin before that, in the
    // tail of the previous chunk, and is skipped (it was found there).
    let mut start = from;
    let mut end = from;
    let (mut hay, mut starts, mut spans) = (String::new(), Vec::new(), Vec::new());
    while start < to && found.len() < limit {
        end = end.saturating_add(LOAD_CHUNK_SIZE).min(to);
        let chunk_start = start.saturating_sub(overlap);
        let text = state.get_text_range(chunk_start, end);
        // a character cut by the end of the chunk belongs to the next one
        let mut cut = text.len();
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let text = &text[..cut];
        // the folded text; `starts` is where in it each character begins,
        // `spans` where that character is in the buffer
        hay.clear();
        starts.clear();
        spans.clear();
        let mut at = chunk_start;
        for c in text.chars() {
            let before = hay.len();
            fold_char(c, lower, &mut hay);
            if hay.len() > before {
                starts.push(before);
                spans.push((at, at + c.len_utf8()));
            }
            at += c.len_utf8();
        }
        let mut searched = 0;
        while let Some(at) = hay[searched..].find(needle) {
            // the match is `first..end` of the folded text, whole characters of it
            let (first, end) = (searched + at, searched + at + needle.len());
            searched = end;
            // the character the folded byte at or before `byte` belongs to
            let character = |byte: usize| starts.partition_point(|&s| s <= byte) - 1;
            let (pos, len) = {
                let (start, _) = spans[character(first)];
                (start, spans[character(end - 1)].1 - start)
            };
            if pos < start {
                continue;
            }
            if whole_words && !whole_word(state, pos, pos + len) {
                continue;
            }
            found.push((pos, len));
            if found.len() == limit {
                break;
            }
        }
        if cut == 0 {
            break;
        }
        start = chunk_start + cut;
    }
    found
}

/// The fuzzy search's `matches` (`pos`, `len`) in the buffer, in order,
/// for the Search dialog's `All`: the 1-based line of each and the text of
/// that line, as fresh's own search reports its matches.
fn fuzzy_lines(state: &mut fresh::state::EditorState, matches: &[(usize, usize)]) -> Vec<(usize, String, usize, usize)> {
    let len = state.buffer.len();
    let (mut line, mut counted) = (1usize, 0usize);
    let mut lines = Vec::with_capacity(matches.len());
    for &(pos, mlen) in matches {
        line += state.get_text_range(counted, pos).bytes().filter(|&b| b == b'\n').count();
        counted = pos;
        // the line's beginning: back from the match, further while none is found
        let mut back = 160usize;
        let line_start = loop {
            let from = pos.saturating_sub(back);
            let before = state.get_text_range(from, pos);
            if let Some(i) = before.rfind('\n') {
                break from + i + 1;
            }
            if from == 0 || back >= 1 << 16 {
                // a character cut at `from` (shown as U+FFFD) is not shown
                break from + usize::from(from > 0 && before.starts_with('\u{fffd}'));
            }
            back *= 4;
        };
        let mut context = state.get_text_range(line_start, pos);
        context.push_str(&state.get_text_range(pos, (pos + mlen).min(len)));
        let after = state.get_text_range((pos + mlen).min(len), (pos + mlen + 512).min(len));
        context.push_str(after.split('\n').next().unwrap_or(""));
        lines.push((line, context, pos, mlen));
    }
    lines
}

/// Whether the match `start..end` stands between non-word characters (as
/// `\b` does for the regular expressions).
fn whole_word(state: &mut fresh::state::EditorState, start: usize, end: usize) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let before = state.get_text_range(start.saturating_sub(4), start);
    let after = state.get_text_range(end, (end + 4).min(state.buffer.len()));
    !before.chars().next_back().is_some_and(word) && !after.chars().next().is_some_and(word)
}


pub enum SearchOutcome {
    Found,
    /// Reached the end (forward) or start (backward), and a match exists on the other side.
    WrapAvailable,
    NotFound,
    InvalidRegex(String),
}

pub struct SearchAll {
    pub menu: crate::vmenu::VMenu,
    pub matches: Vec<(usize, usize)>,
}

pub enum Outcome {
    Open,
    Closed,
    /// Esc or F10 with unsaved changes: Far asks what to do with them.
    AskSave,
    /// F7 in the editor: open the Far Search modal dialog.
    Search,
    /// Shift+F7 in the editor: repeat the last search forward.
    SearchNext,
    /// Alt+F7 in the editor: repeat the last search backward.
    SearchPrev,
    /// Ctrl+F7 in the editor: open Far's Replace (the Search dialog with
    /// `Replace with`).
    Replace,
    /// F1: farsh's help for the editor (`Editor`) or the viewer (`Viewer`).
    Help(&'static str),
}

impl Viewer {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        Self::open_for(path, false)
    }

    /// For the quick view: a file's transfer starts only after the cursor
    /// has stayed on it a moment.
    pub fn open_quick(path: &Path) -> std::io::Result<Self> {
        Self::open_for(path, true)
    }

    /// F4: the file in the editor (a file that is not there yet is a new one).
    pub fn open_edit(path: &Path) -> std::io::Result<Self> {
        let mut viewer = Self::empty(&path.display().to_string());
        viewer.path = path.to_path_buf();
        viewer.size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let editor = EditorView::open(path, 80, 24, crate::fresh_view::editor_options()).map_err(std::io::Error::other)?;
        viewer.editor = Some(editor);
        viewer.edit = true;
        Ok(viewer)
    }

    /// Whether there are changes not saved.
    pub fn modified(&mut self) -> bool {
        self.editor.as_mut().is_some_and(|editor| editor.session().modified())
    }

    /// F2: writes the file (Ctrl+S of the editor).
    pub fn save(&mut self) {
        if let Some(editor) = &mut self.editor {
            let _ = editor.event(Event::Key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)), 0, 1);
        }
    }

    fn open_for(path: &Path, quick: bool) -> std::io::Result<Self> {
        let mut viewer = Self::empty(&path.display().to_string());
        viewer.path = path.to_path_buf();
        viewer.size = std::fs::metadata(path)?.len();
        if let Some(media) = crate::srp::Media::start(path, quick) {
            viewer.media = Some(media);
            return Ok(viewer);
        }
        if crate::qview::is_binary(path) {
            return Err(std::io::Error::other("a binary file: nothing to show"));
        }
        let options = crate::fresh_view::viewer_options_in("Viewer.Text", "Viewer.Text.Selected");
        let editor = EditorView::open(path, 80, 24, options).map_err(std::io::Error::other)?;
        viewer.editor = Some(editor);
        Ok(viewer)
    }

    fn empty(name: &str) -> Self {
        Self {
            name: name.into(),
            editor: None,
            dragged: false,
            reported: false,
            edit: false,
            size: 0,
            page: 20,
            media: None,
            media_top: 0,
            media_end: false,
            path: std::path::PathBuf::new(),
            streams: crate::srp::Streams::default(),
            stream_key: None,
            stream_list: None,
            stream_note: None,
            last_search: None,
        }
    }

    /// Paints a placement (or why there is none) into a rectangle; false if
    /// this viewer shows text.
    /// `bg` is the background of the placement's cells: what Som shows around a
    /// picture, and what it fills a widget with when it takes it from the cells.
    fn paint_media(&mut self, grid: &mut Grid, x: u16, y: u16, width: u16, height: u16, bg: Color) -> bool {
        let Some(media) = &self.media else { return false };
        match media.status() {
            crate::srp::Status::Failed(message) => {
                let shown: String = message.chars().take(width as usize).collect();
                grid.put(x, y, &shown, FG(), BG());
            }
            _ if media.kind == crate::srp::Kind::Markdown => {
                // the rows of cells Som has asked for so far, seen through a window of the screen's height
                let total = media.rows() as usize;
                if std::mem::take(&mut self.media_end) {
                    self.media_top = total.saturating_sub(height as usize);
                }
                // Som grows the rows to the real height of the text: the last row of it stops at the
                // bottom of the window, and scrolling back starts at once (nothing is "scrolled past")
                self.media_top = self.media_top.min(total.saturating_sub(height as usize));
                let shown = total.saturating_sub(self.media_top).min(height as usize) as u16;
                grid.place_from(x, y, width, shown, self.media_top as u16, media.ids(), bg);
            }
            _ => grid.place(x, y, width, height, media.ids(), bg),
        }
        true
    }

    fn shows_document(&self) -> bool {
        self.media.as_ref().is_some_and(|media| media.kind == crate::srp::Kind::Markdown)
    }

    /// Something of the transfer to Som changed (status, the track of a list) that is not drawn yet.
    pub fn busy(&self) -> bool {
        self.media.as_ref().is_some_and(crate::srp::Media::busy)
    }

    /// The editor wants a frame without any input (a file just opened, highlighting).
    pub fn animating(&mut self) -> bool {
        self.editor.as_mut().is_some_and(|editor| editor.next_frame().is_some())
    }

    /// The file's name, as the screens list shows it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Scrolls a document (Som's, drawn by its rows); text is the editor's.
    fn scroll_document(&mut self, rows: isize) {
        // clamped when painted, when the number of rows and the height are known
        self.media_top = (self.media_top as isize + rows).max(0) as usize;
    }

    /// The wheel scrolls three lines at a time (the editor's own step in text).
    pub fn mouse(&mut self, event: MouseEvent) {
        if self.shows_document() {
            match event.kind {
                crossterm::event::MouseEventKind::ScrollUp => self.scroll_document(-3),
                crossterm::event::MouseEventKind::ScrollDown => self.scroll_document(3),
                _ => {}
            }
        } else if let Some(editor) = &mut self.editor {
            let _ = editor.event(Event::Mouse(event), 0, 1);
            self.dragged = copy_on_select(editor, event, self.dragged, 0, 1);
        }
    }

    /// What went wrong with the placement, once: the screen answers it with
    /// Far's error dialog (the viewer also says "failed" in its bar).
    pub fn take_failure(&mut self) -> Option<String> {
        if self.reported {
            return None;
        }
        let crate::srp::Status::Failed(message) = self.media.as_ref()?.status() else { return None };
        self.reported = true;
        Some(format!("{}
{message}", self.name))
    }

    /// The editor goes about its own business (a file read, highlighting, an
    /// animation): `true` when what it shows has changed.
    pub fn tick(&mut self) -> bool {
        self.editor.as_mut().is_some_and(|editor| editor.tick().unwrap_or(false))
    }

    /// `a` goes to the next audio stream of a video, `s` to the next subtitle
    /// stream and then to none (as `somsrp -a <n> -s <n>`): the video starts
    /// again with them. Where the streams cannot be listed, `a` or `s` and a
    /// digit choose one by its number.
    fn choose_stream(&mut self, key: KeyCode) -> bool {
        let is_video = self.media.as_ref().is_some_and(|media| media.kind == crate::srp::Kind::Video);
        match (key, self.stream_key.take()) {
            // `i`: the placement's info line — transfer speed, frames lost.
            (KeyCode::Char('i'), _) if is_video => {
                self.media.as_ref().inspect(|media| media.toggle_info());
                true
            }
            (KeyCode::Char(letter @ ('a' | 's')), _) if is_video => {
                let path = self.path.clone();
                let list = self.stream_list.get_or_insert_with(|| crate::srp::streams::list(&path)).clone();
                match list {
                    Some(list) => self.next_stream(letter, &list),
                    None => self.stream_key = Some(letter),
                }
                true
            }
            (KeyCode::Char(digit), Some(letter)) if digit.is_ascii_digit() => {
                let number = Some(digit.to_digit(10).unwrap_or(0));
                match letter {
                    'a' => self.streams.audio = number,
                    _ => self.streams.subtitle = number,
                }
                self.restart();
                true
            }
            _ => false,
        }
    }

    fn next_stream(&mut self, letter: char, list: &crate::srp::streams::StreamList) {
        let (labels, what) = if letter == 'a' { (&list.audio, "audio") } else { (&list.subtitle, "subtitles") };
        let len = labels.len() as u32;
        let current = if letter == 'a' { self.streams.audio } else { self.streams.subtitle };
        let next = match (letter, current) {
            (_, _) if len == 0 => {
                self.stream_note = Some(format!("no {what}"));
                return;
            }
            ('a', _) if len == 1 => {
                self.stream_note = Some(format!("the only audio: {}", labels[0]));
                return;
            }
            // Som starts with the first audio stream FFmpeg deems best, usually the first
            ('a', current) => Some((current.unwrap_or(0) + 1) % len),
            (_, None) => Some(0),
            (_, Some(index)) if index + 1 < len => Some(index + 1),
            _ => None,
        };
        self.stream_note = Some(match next {
            Some(index) => format!("{what} {}/{len}: {}", index + 1, labels[index as usize]),
            None => "subtitles off".to_string(),
        });
        if letter == 'a' {
            self.streams.audio = next;
        } else {
            self.streams.subtitle = next;
        }
        self.restart();
    }

    /// The video again with the streams chosen; the old placement is dropped
    /// (and stopped) when the new one takes its place.
    fn restart(&mut self) {
        self.media = crate::srp::Media::start_with(&self.path, false, self.streams);
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        if self.choose_stream(key.code) {
            return Outcome::Open;
        }
        let plain = key.modifiers.is_empty();
        let shift = key.modifiers == KeyModifiers::SHIFT;
        let alt = key.modifiers == KeyModifiers::ALT;
        if self.edit {
            return self.edit_key(key);
        }
        match key.code {
            KeyCode::F(1) if plain => return Outcome::Help("Viewer"),
            // F7 search is available in view mode too (only for text files)
            KeyCode::F(7) if plain && self.editor.is_some() => return Outcome::Search,
            KeyCode::F(7) if shift && self.editor.is_some() => return Outcome::SearchNext,
            KeyCode::F(7) if alt && self.editor.is_some() => return Outcome::SearchPrev,
            KeyCode::F(6) if plain && self.editor.is_some() => self.switch_edit(true),
            KeyCode::Esc | KeyCode::F(3) | KeyCode::F(10) | KeyCode::Char('q') if plain => return if self.modified() { Outcome::AskSave } else { Outcome::Closed },
            // the previous and next track of a list, as in somsrp
            KeyCode::Char('n' | 'N') if self.media.as_ref().is_some_and(crate::srp::Media::is_list) => {
                self.media.as_ref().inspect(|media| media.step(1));
            }
            KeyCode::Char('p' | 'P') if self.media.as_ref().is_some_and(crate::srp::Media::is_list) => {
                self.media.as_ref().inspect(|media| media.step(-1));
            }
            _ if self.shows_document() => {
                let page = self.page.max(1) as isize;
                match key.code {
                    KeyCode::Up => self.scroll_document(-1),
                    KeyCode::Down | KeyCode::Enter => self.scroll_document(1),
                    KeyCode::PageUp => self.scroll_document(-page),
                    KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_document(page),
                    KeyCode::Home => self.media_top = 0,
                    KeyCode::End => self.media_end = true,
                    _ => {}
                }
            }
            // the viewer has the keys of a viewer only: nothing is edited here
            KeyCode::F(_) => {}
            _ if viewing_key(&key) => {
                if let Some(editor) = &mut self.editor {
                    // Far's viewer: Enter goes a line down, Space a page
                    let key = match key.code {
                        KeyCode::Enter if plain => KeyEvent::new(KeyCode::Down, key.modifiers),
                        KeyCode::Char(' ') if plain => KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                        _ => clipboard_key(&key).unwrap_or(key),
                    };
                    let _ = editor.event(Event::Key(key), 0, 1);
                }
            }
            _ => {}
        }
        Outcome::Open
    }

    /// F6: the text editable, or read-only again.
    fn switch_edit(&mut self, edit: bool) {
        if let Some(editor) = &mut self.editor {
            editor.session().set_read_only(!edit);
            self.edit = edit;
        }
    }

    /// A key in the editor: Far's, then the editor's own.
    fn edit_key(&mut self, key: KeyEvent) -> Outcome {
        let shift = key.modifiers == KeyModifiers::SHIFT;
        let alt = key.modifiers == KeyModifiers::ALT;
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::F(2) if plain => self.save(),
            KeyCode::F(1) if plain => return Outcome::Help("Editor"),
            KeyCode::F(7) if plain => return Outcome::Search,
            KeyCode::F(7) if shift => return Outcome::SearchNext,
            KeyCode::F(7) if alt => return Outcome::SearchPrev,
            KeyCode::F(7) if key.modifiers == KeyModifiers::CONTROL => return Outcome::Replace,
            // Shift+F10: save and quit
            KeyCode::F(10) if shift => {
                self.save();
                return if self.modified() { Outcome::Open } else { Outcome::Closed };
            }
            KeyCode::F(6) if plain => {
                // to the viewer: the changes stay in the buffer, and are asked about at the end
                self.switch_edit(false);
            }
            KeyCode::Esc | KeyCode::F(10) if plain => return if self.modified() { Outcome::AskSave } else { Outcome::Closed },
            _ if let Some(key) = clipboard_key(&key) => {
                if let Some(editor) = &mut self.editor {
                    let _ = editor.event(Event::Key(key), 0, 1);
                }
            }
            _ if editing_key(&key) => {
                if let Some(editor) = &mut self.editor {
                    let _ = editor.event(Event::Key(key), 0, 1);
                }
            }
            _ => {}
        }
        Outcome::Open
    }

    /// The word at the cursor and any single-line selection, for the Search
    /// dialog's `Word` and `Selection` buttons.
    pub fn word_and_selection(&mut self) -> (String, String) {
        let Some(editor) = &mut self.editor else { return (String::new(), String::new()) };
        use fresh::primitives::word_navigation::{find_word_end, find_word_start, is_cursor_on_word_char};
        let ed = editor.session().editor();
        let (selection_range, cursor_pos) = {
            let primary = ed.active_cursors().primary();
            (primary.selection_range(), primary.position)
        };
        let selection = if let Some(range) = selection_range {
            let text = ed.active_state_mut().get_text_range(range.start, range.end);
            if !text.is_empty() && !text.contains('\n') { text } else { String::new() }
        } else {
            String::new()
        };
        let word_bounds = {
            let buffer = &ed.active_state().buffer;
            is_cursor_on_word_char(buffer, cursor_pos).then(|| (find_word_start(buffer, cursor_pos), find_word_end(buffer, cursor_pos))).filter(|(s, e)| s < e)
        };
        let word = word_bounds.map_or_else(String::new, |(s, e)| ed.active_state_mut().get_text_range(s, e));
        (word, selection)
    }

    /// Moves the cursor to `pos` and highlights `pos..pos + len` as the active
    /// search match, along with all visible matches in the viewport.
    pub fn jump_to_match(&mut self, pos: usize, len: usize, params: &SearchParams) {
        let Some(editor) = &mut self.editor else { return };
        let ed = editor.session().editor();
        let (s_fg, s_bg, c_fg, c_bg, c_mod) = {
            let theme = ed.theme();
            (theme.search_match_fg, theme.search_match_bg, theme.search_current_match_fg, theme.search_current_match_bg, theme.search_current_match_modifier)
        };
        let win = ed.active_window_mut();
        win.search_case_sensitive = params.case_sensitive;
        win.search_whole_word = params.whole_words;
        win.search_use_regex = params.regex;
        win.clear_search_highlights();
        {
            let primary = win.active_cursors_mut().primary_mut();
            primary.position = pos;
            primary.anchor = None;
        }
        win.ensure_active_cursor_visible_for_navigation(true);
        win.update_search_highlights(&params.text, s_fg, s_bg);
        win.set_current_search_match(pos..pos + len, c_fg, c_bg, c_mod);
        self.last_search = Some(params.clone());
    }

    /// Searches forward or backward from the cursor; when `wrap` is false,
    /// stops at the boundary and reports `WrapAvailable` if a match exists on
    /// the other side of the cursor.
    pub fn search(&mut self, params: &SearchParams, forward: bool, wrap: bool) -> SearchOutcome {
        self.search_ex(params, forward, wrap, true)
    }

    /// [`Self::search`]; with `skip_match` false a match that starts at the
    /// cursor is found again instead of stepped over (a replace begins with
    /// the match under the cursor, Far's CalculateSearchStartPosition).
    pub fn search_ex(&mut self, params: &SearchParams, forward: bool, wrap: bool, skip_match: bool) -> SearchOutcome {
        if params.text.is_empty() {
            return SearchOutcome::NotFound;
        }
        let matcher = match params.matcher() {
            Ok(m) => m,
            Err(e) => return SearchOutcome::InvalidRegex(e),
        };
        let Some(editor) = &mut self.editor else { return SearchOutcome::NotFound };
        let (cursor_pos, buf_len, on_same_match) = {
            let ed = editor.session().editor();
            let win = ed.active_window();
            let pos = win.active_cursors().primary().position;
            let len = ed.active_state().buffer.len();
            let same = skip_match && self.last_search.as_ref().is_some_and(|prev| prev == params)
                && win.current_search_match_range().is_some_and(|r| !r.is_empty() && r.start == pos);
            (pos, len, same)
        };

        let found = {
            let ed = editor.session().editor();
            let state = ed.active_state_mut();
            if forward {
                let start = if on_same_match {
                    let step = state.get_text_range(cursor_pos, (cursor_pos + 4).min(buf_len)).chars().next().map_or(1, char::len_utf8);
                    (cursor_pos + step).min(buf_len)
                } else {
                    cursor_pos
                };
                let ahead = matcher.find(state, start, buf_len, 1).ok().and_then(|v| v.into_iter().next());
                if let Some(m) = ahead {
                    Ok(Some(m))
                } else {
                    let wrapped = matcher.find(state, 0, start, 1).ok().and_then(|v| v.into_iter().next());
                    match wrapped {
                        Some(m) if wrap => Ok(Some(m)),
                        Some(_) => Err(SearchOutcome::WrapAvailable),
                        None => Ok(None),
                    }
                }
            } else {
                let before = find_last_match(state, &matcher, 0, cursor_pos);
                if let Some(m) = before {
                    Ok(Some(m))
                } else {
                    let wrapped = find_last_match(state, &matcher, cursor_pos, buf_len);
                    match wrapped {
                        Some(m) if wrap => Ok(Some(m)),
                        Some(_) => Err(SearchOutcome::WrapAvailable),
                        None => Ok(None),
                    }
                }
            }
        };

        match found {
            Ok(Some((pos, len))) => {
                self.jump_to_match(pos, len, params);
                SearchOutcome::Found
            }
            Ok(None) => SearchOutcome::NotFound,
            Err(outcome) => outcome,
        }
    }

    /// Collects up to 10,000 matches in the file for the Search dialog's `All`
    /// button (`FindAllMenu`).
    pub fn search_all(&mut self, params: &SearchParams) -> Result<Option<SearchAll>, String> {
        if params.text.is_empty() {
            return Ok(None);
        }
        let mut matcher = params.matcher()?;
        let Some(editor) = &mut self.editor else { return Ok(None) };
        // each match: its line, the text of the line, where the match is in the buffer
        let (cursor_pos, found): (usize, Vec<(usize, String, usize, usize)>) = {
            let ed = editor.session().editor();
            let pos = ed.active_cursors().primary().position;
            let state = ed.active_state_mut();
            let found = match &mut matcher {
                Matcher::Regex(query) => {
                    let mut search = fresh::model::buffer::BufferSearch::new(query.clone(), None, true, 10_000, &state.buffer);
                    search.run(&mut state.buffer, None).map_err(|e| e.to_string())?;
                    search.into_found().into_iter().map(|m| (m.line, m.context, m.byte_offset, m.length)).collect()
                }
                Matcher::Fuzzy { .. } => {
                    let matches = matcher.find(state, 0, state.buffer.len(), 10_000)?;
                    fuzzy_lines(state, &matches)
                }
            };
            (pos, found)
        };
        if found.is_empty() {
            return Ok(None);
        }
        let line_w = found.last().map_or(1, |m| m.0.to_string().len());
        let mut line_count = 0usize;
        let mut last_line = 0usize;
        let mut entries = Vec::with_capacity(found.len());
        let mut matches = Vec::with_capacity(found.len());
        for (line, context, pos, len) in found {
            if line != last_line {
                line_count += 1;
                last_line = line;
            }
            let preview: String = context.trim_end_matches(['\r', '\n']).chars().map(|c| if c == '\t' { ' ' } else { c }).take(80).collect();
            entries.push(crate::vmenu::Entry::new(format!("{:>line_w$} \u{2502} {preview}", line)));
            matches.push((pos, len));
        }
        let mut menu = crate::vmenu::VMenu::with(&crate::lang::trs(&format!("Searching for {}", params.text)), entries);
        menu.bottom = crate::lang::trs(&format!("Occurrences: {}, lines: {}", matches.len(), line_count));
        menu.max_height_margin = Some(4);
        menu.show_ampersand = true;
        let selected = matches.iter().position(|&(pos, _)| pos >= cursor_pos).unwrap_or(0);
        menu.select(selected);
        Ok(Some(SearchAll { menu, matches }))
    }

    /// The active search match when it starts at the cursor and is still a
    /// match of `params`: the one a replace asks about first.
    fn match_under_cursor(&mut self, params: &SearchParams) -> Option<(usize, usize)> {
        let matcher = params.matcher().ok()?;
        if self.last_search.as_ref() != Some(params) {
            return None;
        }
        let editor = self.editor.as_mut()?;
        let ed = editor.session().editor();
        let pos = ed.active_window().active_cursors().primary().position;
        let range = ed.active_window().current_search_match_range()?;
        if range.is_empty() || range.start != pos {
            return None;
        }
        let state = ed.active_state_mut();
        let (found_pos, found_len) = matcher.find(state, pos, state.buffer.len(), 1).ok()?.into_iter().next()?;
        (found_pos == pos && found_len == range.len()).then_some((pos, found_len))
    }

    /// `None` for an empty text or a regular expression that does not compile.
    fn query(params: &SearchParams) -> Option<fresh::model::buffer::SearchQuery> {
        if params.text.is_empty() {
            return None;
        }
        fresh::model::buffer::SearchQuery::new(&params.text, params.regex, params.whole_words, params.case_sensitive).ok()
    }

    /// Far's question before a replace: the match under the cursor and what
    /// `replace` puts in its place (a regular expression's `$1`, `${name}`
    /// and `\n` expanded).
    pub fn match_and_replacement(&mut self, params: &SearchParams, replace: &str) -> Option<(String, String)> {
        let (pos, len) = self.match_under_cursor(params)?;
        let edits = self.replacements(params, &[(pos, len)], replace);
        let with = edits[0].2.clone();
        let found = self.editor.as_mut()?.session().editor().active_state_mut().get_text_range(pos, pos + len);
        Some((found, with.clone()))
    }

    /// What `replace` makes of each of the `matches` (`pos`, `len`): the
    /// groups of a regular expression expanded, otherwise the text itself.
    fn replacements(&mut self, params: &SearchParams, matches: &[(usize, usize)], replace: &str) -> Vec<(usize, usize, String)> {
        let Some(editor) = &mut self.editor else { return Vec::new() };
        let regex = if params.regex { Self::query(params) } else { None };
        let state = editor.session().editor().active_state_mut();
        matches
            .iter()
            .map(|&(pos, len)| {
                let text = match (&regex, replace.is_empty()) {
                    (Some(query), false) => state.buffer.expand_replacement(&query.regex, pos, len, replace).unwrap_or_else(|_| replace.to_string()),
                    _ => replace.to_string(),
                };
                (pos, len, text)
            })
            .collect()
    }

    /// Replaces the match under the cursor, leaving the cursor after what was
    /// put in its place (the next one is searched from there).
    pub fn replace_match(&mut self, params: &SearchParams, replace: &str) -> bool {
        let Some((pos, len)) = self.match_under_cursor(params) else { return false };
        let edits = self.replacements(params, &[(pos, len)], replace);
        let end = pos + edits[0].2.len();
        self.substitute(&edits, &format!("Replace '{}'", params.text));
        self.cursor_at(end);
        true
    }

    /// Replace all: every match from the cursor to the end of the file (as
    /// in Far, what is before the cursor is left alone) as one step of the
    /// editor's undo; how many were replaced. `None` for a regular
    /// expression that does not compile.
    pub fn replace_rest(&mut self, params: &SearchParams, replace: &str) -> Option<usize> {
        let matcher = params.matcher().ok()?;
        let editor = self.editor.as_mut()?;
        let (cursor, matches) = {
            let ed = editor.session().editor();
            let pos = ed.active_window().active_cursors().primary().position;
            let state = ed.active_state_mut();
            (pos, matcher.find(state, pos, state.buffer.len(), MAX_REPLACE).ok()?)
        };
        let edits = self.replacements(params, &matches, replace);
        let count = edits.len();
        let end = edits.last().map_or(cursor, |(pos, _, text)| pos + text.len());
        if count > 0 {
            self.substitute(&edits, &format!("Replace all '{}'", params.text));
            self.cursor_at(end);
        }
        Some(count)
    }

    /// Puts each edit's text in place of its range, all in one step of the
    /// editor's undo (Far's undo block of a replace).
    fn substitute(&mut self, edits: &[(usize, usize, String)], description: &str) {
        use fresh::model::event::Event;
        let Some(editor) = &mut self.editor else { return };
        let ed = editor.session().editor();
        let cursor_id = ed.active_cursors().primary_id();
        let mut events = Vec::with_capacity(edits.len() * 2);
        for (pos, len, text) in edits {
            let deleted_text = ed.active_state_mut().get_text_range(*pos, *pos + *len);
            events.push(Event::Delete { range: *pos..*pos + *len, deleted_text, cursor_id });
            events.push(Event::Insert { position: *pos, text: text.clone(), cursor_id });
        }
        if let Some(applied) = ed.apply_events_as_bulk_edit(events, description.to_string()) {
            ed.active_event_log_mut().append(applied);
        }
        // the match that was asked about is gone; the next search highlights afresh
        ed.active_window_mut().clear_search_highlights();
        self.last_search = None;
    }

    /// The cursor (its selection dropped) at `pos`, in sight.
    fn cursor_at(&mut self, pos: usize) {
        let Some(editor) = &mut self.editor else { return };
        let ed = editor.session().editor();
        let win = ed.active_window_mut();
        {
            let primary = win.active_cursors_mut().primary_mut();
            primary.position = pos;
            primary.anchor = None;
        }
        win.ensure_active_cursor_visible_for_navigation(true);
    }

    /// A window of the screen for what Som shows (the quick view's text is
    /// fresh itself, drawn by `qview`), no bars.
    pub fn paint_area(&mut self, grid: &mut Grid, x: u16, y: u16, width: u16, height: u16, bg: Color) {
        self.page = height as usize;
        self.paint_media(grid, x, y, width, height, bg);
    }

    /// What the top bar says on its right: the file's size, or what Som is doing with it.
    fn top_note(&self, modified: bool) -> String {
        let Some(media) = &self.media else {
            return if self.edit && modified { "modified".to_string() } else { format!("{}", self.size) };
        };
        let state = match media.status() {
            crate::srp::Status::Sending => "sending...",
            crate::srp::Status::Failed(_) => "failed",
            _ => "shown by Som",
        };
        let track = match media.position() {
            Some((index, len)) => format!(", track {}/{len} (n, p)", index + 1),
            None => String::new(),
        };
        let streams = match (&self.stream_list, &self.stream_note) {
            (_, Some(note)) if media.kind == crate::srp::Kind::Video => format!(", {note} (a, s)"),
            (Some(None), None) if media.kind == crate::srp::Kind::Video => ", a/s + digit: audio/subtitle stream".to_string(),
            (_, None) if media.kind == crate::srp::Kind::Video => ", a: audio, s: subtitles".to_string(),
            _ => String::new(),
        };
        format!("{state}{track}{streams}")
    }

    /// The whole screen as in Far: the status bar on the first row (the name,
    /// then on the right the size or what Som does with the file), the key bar
    /// on the last, the file between. Returns where the cursor goes.
    pub fn paint(&mut self, grid: &mut Grid) -> Option<(u16, u16)> {
        grid.fill_with(0, 0, grid.cols, grid.rows, FG(), BG());
        let keys = crate::settings::bool(if self.edit { "Editor.ShowKeyBar" } else { "Viewer.ShowKeyBar" }) && crate::settings::bool("Screen.KeyBar");
        let (top, bottom) = (1, u16::from(keys));
        if grid.rows < top + bottom + 1 {
            return None;
        }
        let height = grid.rows - top - bottom;
        let cols = grid.cols as usize;
        // the status bar
        let modified = self.modified();
        let note = self.top_note(modified);
        let name: String = self.name.chars().take(cols.saturating_sub(note.chars().count() + 2)).collect();
        grid.fill_with(0, 0, grid.cols, 1, BAR_FG(), BAR_BG());
        grid.put(0, 0, &name, BAR_FG(), BAR_BG());
        let note_x = cols.saturating_sub(note.chars().count() + 1);
        if note_x > name.chars().count() {
            grid.put(note_x as u16, 0, &note, BAR_FG(), BAR_BG());
        }
        // the file
        self.page = height as usize;
        let mut cursor = None;
        if !self.paint_media(grid, 0, top, grid.cols, height, BG())
            && let Some(editor) = &mut self.editor
        {
            editor.resize(grid.cols, height);
            cursor = editor.paint(grid, 0, top).ok().flatten();
        }
        // the key bar: only what works here has a label
        if keys {
            let set = if self.edit { crate::keybar::Set::Editor } else { crate::keybar::Set::Viewer };
            let labels = crate::keybar::labels(set, crate::modkeys::held(), self.editor.is_some());
            crate::panels::paint_labels(grid, &labels);
        }
        cursor
    }
}

/// Replace all stops here: a match of the empty string would otherwise be
/// found at every byte of the file.
const MAX_REPLACE: usize = 1_000_000;

/// Far's clipboard keys, as the keys fresh knows them: Ctrl+Ins copies,
/// Shift+Ins pastes, Shift+Del cuts. `None` for any other key.
fn clipboard_key(key: &KeyEvent) -> Option<KeyEvent> {
    let ctrl = |c: char| Some(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    let shift = key.modifiers == KeyModifiers::SHIFT;
    match key.code {
        KeyCode::Insert if key.modifiers == KeyModifiers::CONTROL => ctrl('c'),
        KeyCode::Insert if shift => ctrl('v'),
        KeyCode::Delete if shift => ctrl('x'),
        _ => None,
    }
}

/// Whether a key is the viewer's and goes to the embedded fresh: what
/// moves and selects, and what copies (Ctrl+C, Ctrl+Ins). Nothing is put in,
/// taken out or changed in a viewer: the editing keys stay out, Shift+Ins
/// and Shift+Del with them (the user's rule of 2026-11-27).
fn viewing_key(key: &KeyEvent) -> bool {
    use crossterm::event::KeyModifiers as M;
    let m = key.modifiers.intersection(M::SHIFT | M::CONTROL | M::ALT);
    let (plain, shift, ctrl) = (m.is_empty(), m == M::SHIFT, m == M::CONTROL);
    match key.code {
        KeyCode::Char(c) if ctrl && c.to_ascii_lowercase() == 'c' => true,
        KeyCode::Insert if ctrl => true,
        // Far's viewer: Enter a line down, Space a page down
        KeyCode::Enter | KeyCode::Char(' ') if plain => true,
        KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End => plain || shift || ctrl || m == M::SHIFT | M::CONTROL,
        KeyCode::Up | KeyCode::Down => plain || shift,
        KeyCode::PageUp | KeyCode::PageDown => plain || shift,
        _ => false,
    }
}

/// Whether a key is the text's business and goes to the embedded fresh:
/// what is typed, and the moving, selecting and editing keys. Everything
/// else is not farsh's and stays out: fresh's own interface (its command
/// palette, file explorer, tabs, splits, terminal, open dialog, a new
/// document), reached by Ctrl+P, Ctrl+E, Ctrl+B, Ctrl+O, Ctrl+N, F11 and
/// the like, and the keys of farsh itself, which `Viewer::key` took before.
fn editing_key(key: &KeyEvent) -> bool {
    use crossterm::event::KeyModifiers as M;
    let m = key.modifiers.intersection(M::SHIFT | M::CONTROL | M::ALT);
    let (plain, shift, ctrl) = (m.is_empty(), m == M::SHIFT, m == M::CONTROL);
    // moving and selecting; Ctrl+Shift+Left, Ctrl+Shift+Home select a word, to the start
    let moving = plain || shift || ctrl || m == M::SHIFT | M::CONTROL;
    match key.code {
        // undo, redo, copy, cut, paste, select all, delete to the end of the line, save
        KeyCode::Char(c) if ctrl && "zyxcvaks".contains(c.to_ascii_lowercase()) => true,
        // a typed character (AltGr comes as Ctrl+Alt)
        KeyCode::Char(_) => m.is_empty() || shift || m == M::CONTROL | M::ALT,
        KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End => moving,
        // Alt+Up and Alt+Down move the line
        KeyCode::Up | KeyCode::Down => plain || shift || m == M::ALT,
        KeyCode::PageUp | KeyCode::PageDown => plain || shift,
        KeyCode::Backspace | KeyCode::Delete => moving,
        KeyCode::Tab => plain,
        // Shift+Tab: an indent less
        KeyCode::BackTab => plain || shift,
        KeyCode::Enter => plain,
        _ => false,
    }
}

/// Far's GetSearchReplaceString (Far's GetSearchReplaceString).
pub fn search_dialog(params: &SearchParams, word: String, selection: String) -> crate::dialog::Dialog {
    use crate::dialog::{self, Action, Button, Dialog, Item};
    let text: Vec<char> = params.text.chars().collect();
    let cursor = text.len();
    let has_text = !params.text.is_empty();
    let items: Vec<(Item, dialog::Place)> = vec![
        (Item::Label("&Search for".into()), dialog::at(5, 2)),
        (Item::Edit { id: "text", label: None, x: 0, text, cursor, unchanged: has_text, enabled: true, history: true, secret: false }, dialog::span(5, 3, 70)),
        (
            Item::Buttons(vec![
                Button { label: "W&ord", id: "~word", default: false, enabled: !word.is_empty(), stay: true },
                Button { label: "Se&lection", id: "~sel", default: false, enabled: !selection.is_empty(), stay: true },
            ]),
            dialog::span(56, 2, 70),
        ),
        (Item::Separator(None), dialog::at(-1, 4)),
        (Item::Check { id: "case", label: "&Case sensitive", checked: params.case_sensitive, enabled: true }, dialog::at(5, 5)),
        (Item::Check { id: "words", label: "&Whole words", checked: params.whole_words, enabled: true }, dialog::at(5, 6)),
        (Item::Check { id: "fuzzy", label: "Fu&zzy search", checked: params.fuzzy, enabled: !params.regex }, dialog::at(5, 7)),
        (Item::Check { id: "regex", label: "R&egular expressions", checked: params.regex, enabled: true }, dialog::at(39, 5)),
        (Item::Separator(None), dialog::at(-1, 8)),
        (
            Item::Buttons(vec![
                dialog::button("Find next", "next", true),
                dialog::button("Find pre&vious", "prev", false),
                dialog::button("&All", "all", false),
                dialog::button("Cancel", "cancel", false),
            ]),
            dialog::at(-1, 9),
        ),
    ];
    let (items, places): (Vec<Item>, Vec<dialog::Place>) = items.into_iter().unzip();
    let mut dialog = Dialog::placed("Search".into(), (76, 12), items, places, 1, Some(search_hook), Action::EditorSearch { word, selection });
    for id in ["next", "prev", "all"] {
        dialog.enable_button(id, has_text);
    }
    dialog
}

fn search_hook(dialog: &mut crate::dialog::Dialog, event: crate::dialog::Event) {
    search_dialog_hook(dialog, event, &["next", "prev", "all"]);
}

/// Ctrl+F7's modal Replace dialog for the editor: the Search dialog with
/// Far's `Replace with` over the check boxes, and Replace, Replace all, All
/// in place of Find next, Find previous.
pub fn replace_dialog(params: &SearchParams, replace: &str, word: String, selection: String) -> crate::dialog::Dialog {
    use crate::dialog::{self, Action, Button, Dialog, Item};
    let text: Vec<char> = params.text.chars().collect();
    let with: Vec<char> = replace.chars().collect();
    let (text_cursor, with_cursor) = (text.len(), with.len());
    let has_text = !params.text.is_empty();
    let items: Vec<(Item, dialog::Place)> = vec![
        (Item::Label("&Search for".into()), dialog::at(5, 2)),
        (Item::Edit { id: "text", label: None, x: 0, text, cursor: text_cursor, unchanged: has_text, enabled: true, history: true, secret: false }, dialog::span(5, 3, 70)),
        (
            Item::Buttons(vec![
                Button { label: "W&ord", id: "~word", default: false, enabled: !word.is_empty(), stay: true },
                Button { label: "Se&lection", id: "~sel", default: false, enabled: !selection.is_empty(), stay: true },
            ]),
            dialog::span(56, 2, 70),
        ),
        (Item::Label("Re&place with".into()), dialog::at(5, 4)),
        (Item::Edit { id: "repl", label: None, x: 0, text: with, cursor: with_cursor, unchanged: false, enabled: true, history: true, secret: false }, dialog::span(5, 5, 70)),
        (Item::Separator(None), dialog::at(-1, 6)),
        (Item::Check { id: "case", label: "&Case sensitive", checked: params.case_sensitive, enabled: true }, dialog::at(5, 7)),
        (Item::Check { id: "words", label: "&Whole words", checked: params.whole_words, enabled: true }, dialog::at(5, 8)),
        (Item::Check { id: "fuzzy", label: "Fu&zzy search", checked: params.fuzzy, enabled: !params.regex }, dialog::at(5, 9)),
        (Item::Check { id: "regex", label: "R&egular expressions", checked: params.regex, enabled: true }, dialog::at(39, 7)),
        (Item::Check { id: "select_found", label: "Sele&ct found", checked: false, enabled: false }, dialog::at(39, 8)),
        (Item::Separator(None), dialog::at(-1, 10)),
        (
            Item::Buttons(vec![
                dialog::button("&Replace", "replace", true),
                dialog::button("Replace a&ll", "replace_all", false),
                dialog::button("&All", "all", false),
                dialog::button("Cancel", "cancel", false),
            ]),
            dialog::at(-1, 11),
        ),
    ];
    let (items, places): (Vec<Item>, Vec<dialog::Place>) = items.into_iter().unzip();
    let mut dialog = Dialog::placed("Search".into(), (76, 14), items, places, 1, Some(replace_hook), Action::EditorReplace { word, selection });
    for id in REPLACE_BUTTONS {
        dialog.enable_button(id, has_text);
    }
    dialog
}

/// Far's DM_ENABLE of the dialog's `Fuzzy search` check box: grey and
/// untouchable while `on` is false, its state kept.
fn fuzzy_enabled(dialog: &mut crate::dialog::Dialog, on: bool) {
    use crate::dialog::Item;
    let Some(index) = dialog.items().iter().position(|item| matches!(item, Item::Check { id: "fuzzy", .. })) else { return };
    if let Some(Item::Check { enabled, .. }) = dialog.items_mut().get_mut(index) {
        *enabled = on;
    }
    dialog.enable(index, on);
}

/// The buttons of the Replace dialog that need something to search for.
const REPLACE_BUTTONS: [&str; 3] = ["replace", "replace_all", "all"];

fn replace_hook(dialog: &mut crate::dialog::Dialog, event: crate::dialog::Event) {
    search_dialog_hook(dialog, event, &REPLACE_BUTTONS);
}

/// The hook of the Search and the Replace dialog: the buttons that need a
/// text (`buttons`), Word and Selection, and a regular expression that does
/// not compile keeps the dialog open.
fn search_dialog_hook(dialog: &mut crate::dialog::Dialog, event: crate::dialog::Event, buttons: &'static [&'static str]) {
    use crate::dialog::{Action, Event};
    let set_buttons = |dialog: &mut crate::dialog::Dialog, enabled: bool| {
        for id in buttons {
            dialog.enable_button(id, enabled);
        }
    };
    match event {
        Event::Edited("text") => {
            let empty = dialog.values().text("text").is_empty();
            set_buttons(dialog, !empty);
        }
        // regular expressions on: the fuzzy search is grey, its state kept (Far's DN_BTNHCLICK)
        Event::Toggled("regex") => {
            let on = !dialog.values().checked("regex");
            fuzzy_enabled(dialog, on);
        }
        Event::Button("~word") => {
            let word = match dialog.action_mut() {
                Action::EditorSearch { word, .. } | Action::EditorReplace { word, .. } => word.clone(),
                _ => String::new(),
            };
            if !word.is_empty() {
                dialog.set_text("text", &word, false);
                set_buttons(dialog, true);
                dialog.focus_on("text");
            }
        }
        Event::Button("~sel") => {
            let sel = match dialog.action_mut() {
                Action::EditorSearch { selection, .. } | Action::EditorReplace { selection, .. } => selection.clone(),
                _ => String::new(),
            };
            if !sel.is_empty() {
                dialog.set_text("text", &sel, false);
                set_buttons(dialog, true);
                dialog.focus_on("text");
            }
        }
        Event::Closing(id) if buttons.contains(&id) => {
            let values = dialog.values();
            let params = SearchParams::from_values(&values);
            if let Err(err) = params.matcher() {
                dialog.message_over("Error", &[&err.to_string()], &[("OK", "ok")]);
            }
        }
        _ => {}
    }
}

/// Finds the last match of `query` starting in `from..to`, stepping backward
/// in chunks so large files do not scan from byte 0.
fn find_last_match(state: &mut fresh::state::EditorState, matcher: &Matcher, from: usize, to: usize) -> Option<(usize, usize)> {
    if from >= to {
        return None;
    }
    let chunk = fresh::model::buffer::LOAD_CHUNK_SIZE;
    if to - from <= chunk * 4 {
        return matcher.find(state, from, to, usize::MAX).ok()?.into_iter().last();
    }
    let overlap = matcher.overlap().max(4096);
    let mut end = to;
    while end > from {
        let start = end.saturating_sub(chunk).max(from);
        let search_end = (end + overlap).min(to);
        if let Ok(matches) = matcher.find(state, start, search_end, usize::MAX)
            && let Some(found) = matches.into_iter().rfind(|&(pos, _)| pos < end)
        {
            return Some(found);
        }
        if start == from {
            break;
        }
        end = start;
    }
    None
}

/// A text selected with the mouse goes to the clipboard when the button is let
/// go, as in a terminal: a drag is followed by the editor's own copy (Ctrl+C).
/// Returns whether a drag is going on.
pub fn copy_on_select(editor: &mut EditorView, event: MouseEvent, dragging: bool, x: u16, y: u16) -> bool {
    use crossterm::event::{MouseButton, MouseEventKind};
    match event.kind {
        MouseEventKind::Drag(MouseButton::Left) => true,
        MouseEventKind::Up(MouseButton::Left) if dragging => {
            let _ = editor.event(Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), x, y);
            false
        }
        MouseEventKind::Down(_) | MouseEventKind::Up(_) => false,
        _ => dragging,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn a_and_s_go_through_the_streams_the_video_has() {
        let list = crate::srp::streams::StreamList {
            audio: vec!["rus, AC3".into(), "eng, AAC".into()],
            subtitle: vec!["rus, SUBRIP".into()],
        };
        let mut viewer = Viewer::empty("film.mkv");
        viewer.path = "film.mkv".into();
        viewer.next_stream('a', &list);
        assert_eq!(viewer.streams.audio, Some(1));
        assert_eq!(viewer.stream_note.as_deref(), Some("audio 2/2: eng, AAC"));
        viewer.next_stream('a', &list);
        assert_eq!(viewer.streams.audio, Some(0));
        viewer.next_stream('s', &list);
        assert_eq!((viewer.streams.subtitle, viewer.stream_note.as_deref()), (Some(0), Some("subtitles 1/1: rus, SUBRIP")));
        viewer.next_stream('s', &list);
        assert_eq!((viewer.streams.subtitle, viewer.stream_note.as_deref()), (None, Some("subtitles off")));

        let lone = crate::srp::streams::StreamList { audio: vec!["AAC".into()], subtitle: vec![] };
        viewer.next_stream('a', &lone);
        assert_eq!(viewer.stream_note.as_deref(), Some("the only audio: AAC"));
        viewer.next_stream('s', &lone);
        assert_eq!(viewer.stream_note.as_deref(), Some("no subtitles"));
    }

    fn temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("farsh-view-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn rows(grid: &mut Grid) -> Vec<String> {
        (0..grid.rows).map(|y| (0..grid.cols).map(|x| grid.cell_mut(x, y).unwrap().text.clone()).collect()).collect()
    }

    #[test]
    fn the_screen_is_a_status_bar_the_file_and_the_key_bar() {
        let text: String = (1..=100).map(|n| format!("line {n}\n")).collect();
        let path = temp_file("t.txt", text.as_bytes());
        let mut viewer = Viewer::open(&path).unwrap();
        let mut grid = Grid::new(100, 12);
        viewer.tick();
        viewer.paint(&mut grid);
        let screen = rows(&mut grid);
        assert!(screen[0].contains("t.txt"), "the name on the status bar: {:?}", screen[0]);
        assert!(screen[0].trim_end().ends_with("792"), "the size on its right: {:?}", screen[0]);
        assert!(screen[1].starts_with("line 1 "), "{screen:#?}");
        assert!(screen[10].starts_with("line 10"), "the file down to the row above the key bar: {screen:#?}");
        assert!(screen[11].contains("3Quit") && screen[11].contains("10Quit") && screen[11].contains("12Scree"), "{:?}", screen[11]);
        // the bars are in Far's colors, the text in the viewer's
        assert_eq!(grid.cell_mut(0, 0).unwrap().bg, BAR_BG());
        assert_eq!(grid.cell_mut(30, 5).unwrap().bg, BG());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn keys_scroll_the_text_enter_and_space_as_in_far_and_esc_closes() {
        let text: String = (1..=100).map(|n| format!("line {n}\n")).collect();
        let path = temp_file("t.txt", text.as_bytes());
        let mut viewer = Viewer::open(&path).unwrap();
        let mut grid = Grid::new(40, 12);
        viewer.paint(&mut grid);
        viewer.key(key(KeyCode::Enter));
        viewer.tick();
        viewer.paint(&mut grid);
        assert!(rows(&mut grid)[1].starts_with("line 1"), "the cursor moved, the view did not yet");
        viewer.key(key(KeyCode::Char(' ')));
        viewer.key(key(KeyCode::Char(' ')));
        viewer.tick();
        viewer.paint(&mut grid);
        assert!(!rows(&mut grid)[1].starts_with("line 1 "), "a page down scrolls: {:?}", rows(&mut grid)[1]);
        // read-only: typing changes nothing
        viewer.key(key(KeyCode::Char('x')));
        assert!(!viewer.editor.as_mut().unwrap().session().modified());
        assert!(matches!(viewer.key(key(KeyCode::Esc)), Outcome::Closed));
        assert!(matches!(viewer.key(key(KeyCode::F(3))), Outcome::Closed));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_binary_file_is_an_error_not_a_hex_view() {
        let path = temp_file("b.bin", b"MZ\x90\x00\x03\x00\x00\x00");
        let error = Viewer::open(&path).err().expect("an error");
        assert!(error.to_string().contains("binary"), "{error}");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn f4_edits_f2_saves_and_esc_asks_about_changes() {
        let path = temp_file("e.txt", b"hello
");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let mut grid = Grid::new(100, 10);
        viewer.paint(&mut grid);
        assert!(matches!(viewer.key(key(KeyCode::Esc)), Outcome::Closed), "nothing changed: no question");
        drop(viewer);
        let mut viewer = Viewer::open_edit(&path).unwrap();
        viewer.paint(&mut grid);
        viewer.key(key(KeyCode::Char('X')));
        viewer.tick();
        viewer.paint(&mut grid);
        let screen = rows(&mut grid);
        assert!(screen[1].starts_with("Xhello"), "{screen:#?}");
        assert!(screen[0].trim_end().ends_with("modified"), "{:?}", screen[0]);
        assert!(screen[9].contains("2Save") && screen[9].contains("6View"), "{:?}", screen[9]);
        // Esc with changes asks; F2 writes the file and then Esc closes
        assert!(matches!(viewer.key(key(KeyCode::Esc)), Outcome::AskSave));
        viewer.key(key(KeyCode::F(2)));
        viewer.tick();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Xhello
");
        assert!(matches!(viewer.key(key(KeyCode::Esc)), Outcome::Closed));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn shift_f10_saves_and_quits_and_f6_goes_between_viewer_and_editor() {
        let path = temp_file("s.txt", b"abc
");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        viewer.paint(&mut Grid::new(80, 10));
        viewer.key(key(KeyCode::Char('Z')));
        viewer.tick();
        let shift_f10 = KeyEvent::new(KeyCode::F(10), KeyModifiers::SHIFT);
        assert!(matches!(viewer.key(shift_f10), Outcome::Closed));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Zabc
");
        // F3 viewer: F6 makes it an editor, F6 again a viewer
        let mut viewer = Viewer::open(&path).unwrap();
        viewer.paint(&mut Grid::new(80, 10));
        viewer.key(key(KeyCode::Char('Q')));
        assert!(!viewer.modified(), "read-only");
        viewer.key(key(KeyCode::F(6)));
        viewer.key(key(KeyCode::Char('Q')));
        assert!(viewer.modified(), "now an editor");
        viewer.key(key(KeyCode::F(6)));
        assert!(!viewer.edit);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_file_that_is_not_there_yet_opens_in_the_editor_and_is_written_by_f2() {
        let dir = std::env::temp_dir().join(format!("farsh-new-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fresh.txt");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let mut grid = Grid::new(60, 12);
        viewer.tick();
        viewer.paint(&mut grid);
        for c in "new".chars() {
            viewer.key(key(KeyCode::Char(c)));
        }
        viewer.key(key(KeyCode::F(2)));
        std::thread::sleep(std::time::Duration::from_millis(300));
        viewer.tick();
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "new");
        drop(viewer);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn cursor_pos(viewer: &mut Viewer) -> usize {
        viewer.editor.as_mut().unwrap().session().editor().active_cursors().primary().position
    }

    #[test]
    fn f7_shift_f7_and_alt_f7_dispatch_search_outcomes_in_editor() {
        let path = temp_file("keys.txt", b"hello world\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        assert!(matches!(viewer.key(key(KeyCode::F(7))), Outcome::Search));
        assert!(matches!(viewer.key(KeyEvent::new(KeyCode::F(7), KeyModifiers::SHIFT)), Outcome::SearchNext));
        assert!(matches!(viewer.key(KeyEvent::new(KeyCode::F(7), KeyModifiers::ALT)), Outcome::SearchPrev));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn fresh_s_own_keys_stay_out_of_the_editor() {
        use crossterm::event::KeyModifiers as M;
        let outside = [
            (KeyCode::Char('n'), M::CONTROL),
            (KeyCode::Char('p'), M::CONTROL),
            (KeyCode::Char('e'), M::CONTROL),
            (KeyCode::Char('b'), M::CONTROL),
            (KeyCode::Char('o'), M::CONTROL),
            (KeyCode::Char('f'), M::CONTROL),
            (KeyCode::Char('g'), M::CONTROL),
            (KeyCode::Char('d'), M::CONTROL),
            (KeyCode::Char('w'), M::CONTROL),
            (KeyCode::Char('l'), M::CONTROL),
            (KeyCode::Char('j'), M::CONTROL),
            (KeyCode::Char('q'), M::CONTROL),
            (KeyCode::Char(','), M::CONTROL),
            (KeyCode::Char('`'), M::CONTROL),
            (KeyCode::Char('\\'), M::CONTROL),
            (KeyCode::Char('1'), M::CONTROL),
            (KeyCode::Char('p'), M::CONTROL | M::SHIFT),
            (KeyCode::Char('f'), M::CONTROL | M::SHIFT),
            (KeyCode::Char('t'), M::CONTROL | M::SHIFT),
            (KeyCode::Char('n'), M::CONTROL | M::SHIFT),
            (KeyCode::Char('z'), M::CONTROL | M::SHIFT),
            (KeyCode::Char('x'), M::ALT),
            (KeyCode::Char('1'), M::ALT),
            (KeyCode::Left, M::ALT),
            (KeyCode::Tab, M::CONTROL),
            (KeyCode::BackTab, M::CONTROL),
            (KeyCode::Insert, M::NONE),
            (KeyCode::Insert, M::CONTROL),
            (KeyCode::Insert, M::SHIFT | M::CONTROL),
            (KeyCode::Delete, M::SHIFT | M::CONTROL),
            (KeyCode::Up, M::CONTROL),
            (KeyCode::Down, M::CONTROL),
            (KeyCode::PageDown, M::CONTROL),
            (KeyCode::Enter, M::CONTROL),
            (KeyCode::Enter, M::SHIFT),
        ];
        let inside = [
            // (the key, the text after it, where the cursor is)
            (KeyEvent::new(KeyCode::Char('x'), M::NONE), "xalpha beta gamma\ndelta\n", 1),
            (KeyEvent::new(KeyCode::End, M::SHIFT | M::CONTROL), "alpha beta gamma\ndelta\n", 23),
            (KeyEvent::new(KeyCode::Right, M::SHIFT | M::CONTROL), "alpha beta gamma\ndelta\n", 5),
            (KeyEvent::new(KeyCode::Up, M::ALT), "alpha beta gamma\ndelta\n", 0),
            (KeyEvent::new(KeyCode::Char('z'), M::CONTROL), "alpha beta gamma\ndelta\n", 0),
            (KeyEvent::new(KeyCode::Char('a'), M::CONTROL), "alpha beta gamma\ndelta\n", 23),
            (KeyEvent::new(KeyCode::Char('q'), M::CONTROL | M::ALT), "qalpha beta gamma\ndelta\n", 1),
        ];
        for (code, modifiers) in outside {
            let path = temp_file("outside.txt", b"alpha beta gamma\ndelta\n");
            let mut viewer = Viewer::open_edit(&path).unwrap();
            viewer.key(KeyEvent::new(code, modifiers));
            let mut grid = Grid::new(60, 8);
            viewer.paint(&mut grid);
            assert_eq!(text(&mut viewer), "alpha beta gamma\ndelta\n", "{code:?} {modifiers:?} changed the text");
            assert_eq!(cursor_pos(&mut viewer), 0, "{code:?} {modifiers:?} moved the cursor");
            let screen = rows(&mut grid).join("\n");
            assert!(!screen.contains(['\u{250c}', '\u{2551}']), "{code:?} {modifiers:?} opened something:\n{screen}");
            // the same in the viewer
            let mut viewer = Viewer::open(&path).unwrap();
            viewer.key(KeyEvent::new(code, modifiers));
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
        for (key, after, pos) in inside {
            let path = temp_file("inside.txt", b"alpha beta gamma\ndelta\n");
            let mut viewer = Viewer::open_edit(&path).unwrap();
            viewer.key(key);
            assert_eq!(text(&mut viewer), after, "{key:?}");
            assert_eq!(cursor_pos(&mut viewer), pos, "{key:?}");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn far_s_clipboard_keys_copy_paste_and_cut() {
        use crossterm::event::KeyModifiers as M;
        let key = |code: KeyCode, m: M| KeyEvent::new(code, m);
        let path = temp_file("clipboard.txt", b"alpha beta gamma\ndelta\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        // Shift+Del cuts the line, Shift+Ins puts it back
        viewer.key(key(KeyCode::End, M::SHIFT));
        viewer.key(key(KeyCode::Delete, M::SHIFT));
        assert_eq!(text(&mut viewer), "\ndelta\n");
        viewer.key(key(KeyCode::Home, M::NONE));
        viewer.key(key(KeyCode::Insert, M::SHIFT));
        assert_eq!(text(&mut viewer), "alpha beta gamma\ndelta\n");
        // Ctrl+Ins copies the first word, Shift+Ins pastes it at the end
        viewer.key(key(KeyCode::Home, M::NONE));
        viewer.key(key(KeyCode::Right, M::CONTROL | M::SHIFT));
        viewer.key(key(KeyCode::Insert, M::CONTROL));
        assert_eq!(text(&mut viewer), "alpha beta gamma\ndelta\n", "a copy changes nothing");
        viewer.key(key(KeyCode::End, M::CONTROL));
        viewer.key(key(KeyCode::Insert, M::SHIFT));
        assert_eq!(text(&mut viewer), "alpha beta gamma\ndelta\nalpha");
        // in the viewer only the copy is a key: the paste and the cut are not passed
        assert!(viewing_key(&key(KeyCode::Insert, M::CONTROL)));
        assert!(viewing_key(&key(KeyCode::Char('C'), M::CONTROL)));
        for (code, modifiers) in [(KeyCode::Insert, M::SHIFT), (KeyCode::Delete, M::SHIFT), (KeyCode::Char('v'), M::CONTROL), (KeyCode::Backspace, M::NONE), (KeyCode::Delete, M::NONE), (KeyCode::Tab, M::NONE), (KeyCode::Char('x'), M::NONE)] {
            assert!(!viewing_key(&key(code, modifiers)), "{code:?} {modifiers:?} is not a viewer's key");
        }
        for (code, modifiers) in [(KeyCode::Down, M::NONE), (KeyCode::Right, M::SHIFT), (KeyCode::End, M::CONTROL), (KeyCode::PageUp, M::NONE), (KeyCode::Left, M::SHIFT | M::CONTROL)] {
            assert!(viewing_key(&key(code, modifiers)), "{code:?} {modifiers:?} is a viewer's key");
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn f1_asks_for_the_help_of_the_editor_or_the_viewer() {
        let path = temp_file("f1.txt", b"hello
");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        assert!(matches!(viewer.key(key(KeyCode::F(1))), Outcome::Help("Editor")));
        assert!(matches!(viewer.key(KeyEvent::new(KeyCode::F(1), KeyModifiers::SHIFT)), Outcome::Open), "Shift+F1 is not F1");
        let mut viewer = Viewer::open(&path).unwrap();
        assert!(matches!(viewer.key(key(KeyCode::F(1))), Outcome::Help("Viewer")));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn search_dialog_renders_fars_controls_and_picks_word_and_selection() {
        let mut dialog = search_dialog(&SearchParams::default(), "alpha".into(), "beta".into());
        let mut grid = Grid::new(90, 20);
        dialog.paint(&mut grid);
        let screen = rows(&mut grid).join("\n");
        for text in ["Search", "Search for", "Word", "Selection", "Case sensitive", "Whole words", "Fuzzy search", "Regular expressions", "Find next", "Find previous", "All", "Cancel"] {
            assert!(screen.contains(text), "missing {text:?} in:\n{screen}");
        }
        // Empty query disables Find next / Find previous / All, so Enter does not accept.
        assert!(matches!(dialog.key(key(KeyCode::Enter)), crate::dialog::Outcome::Open));
        // Alt+O picks Word and enables Find next.
        assert!(matches!(dialog.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::ALT)), crate::dialog::Outcome::Open));
        assert_eq!(dialog.values().text("text"), "alpha");
        // Alt+L picks Selection.
        assert!(matches!(dialog.key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT)), crate::dialog::Outcome::Open));
        assert_eq!(dialog.values().text("text"), "beta");
        // Pressing Enter accepts with "next".
        match dialog.key(key(KeyCode::Enter)) {
            crate::dialog::Outcome::Pressed(_, id, values) => {
                assert_eq!(id, "next");
                assert_eq!(values.text("text"), "beta");
            }
            _ => panic!("expected Pressed(next)"),
        }
    }

    #[test]
    fn search_dialog_keeps_open_on_invalid_regex() {
        let params = SearchParams { text: "[unclosed".into(), regex: true, ..SearchParams::default() };
        let mut dialog = search_dialog(&params, String::new(), String::new());
        let mut grid = Grid::new(90, 20);
        dialog.paint(&mut grid);
        assert!(matches!(dialog.key(key(KeyCode::Enter)), crate::dialog::Outcome::Open));
        dialog.paint(&mut grid);
        assert!(rows(&mut grid).join("\n").contains("Error"));
    }

    /// The whole text of the editor in `viewer`.
    fn text(viewer: &mut Viewer) -> String {
        let ed = viewer.editor.as_mut().unwrap().session().editor();
        let len = ed.active_state().buffer.len();
        ed.active_state_mut().get_text_range(0, len)
    }


    #[test]
    fn ctrl_f7_is_replace_in_the_editor_and_nothing_in_the_viewer() {
        let path = temp_file("ctrl-f7.txt", b"hello world\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        assert!(matches!(viewer.key(KeyEvent::new(KeyCode::F(7), KeyModifiers::CONTROL)), Outcome::Replace));
        let mut viewer = Viewer::open(&path).unwrap();
        assert!(matches!(viewer.key(KeyEvent::new(KeyCode::F(7), KeyModifiers::CONTROL)), Outcome::Open));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn replace_dialog_renders_fars_controls_and_accepts_with_replace() {
        let params = SearchParams { text: "old".into(), ..SearchParams::default() };
        let mut dialog = replace_dialog(&params, "new", String::new(), String::new());
        let mut grid = Grid::new(90, 20);
        dialog.paint(&mut grid);
        let screen = rows(&mut grid).join("\n");
        for part in ["Replace with", "Replace all", "Select found", "Cancel"] {
            assert!(screen.contains(part), "missing {part:?} in:\n{screen}");
        }
        assert_eq!(dialog.values().text("repl"), "new");
        match dialog.key(key(KeyCode::Enter)) {
            crate::dialog::Outcome::Pressed(action, id, values) => {
                assert_eq!(id, "replace");
                assert!(matches!(action, crate::dialog::Action::EditorReplace { .. }));
                assert_eq!(values.text("repl"), "new");
            }
            _ => panic!("expected Pressed(replace)"),
        }
        // nothing to search for: Replace stays disabled
        let mut dialog = replace_dialog(&SearchParams::default(), "", String::new(), String::new());
        assert!(matches!(dialog.key(key(KeyCode::Enter)), crate::dialog::Outcome::Open));
    }

    #[test]
    fn replace_asks_about_the_match_under_cursor_then_the_next_ones() {
        let path = temp_file("replace.txt", b"foo bar foo\nfoo\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let params = SearchParams { text: "foo".into(), ..SearchParams::default() };
        // from the top of the file: the first match
        assert!(matches!(viewer.search_ex(&params, true, false, false), SearchOutcome::Found));
        assert_eq!(viewer.match_and_replacement(&params, "XX"), Some(("foo".into(), "XX".into())));
        assert!(viewer.replace_match(&params, "XX"));
        assert_eq!(text(&mut viewer), "XX bar foo\nfoo\n");
        assert!(viewer.modified());
        assert_eq!(cursor_pos(&mut viewer), 2, "the cursor is after what replaced the match");
        // the match asked about is gone: nothing is under the cursor any more
        assert!(!viewer.replace_match(&params, "XX"));
        // the next one forward
        assert!(matches!(viewer.search_ex(&params, true, false, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 7);
        // Skip steps over it
        assert!(matches!(viewer.search_ex(&params, true, false, true), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 11);
        assert!(viewer.replace_match(&params, "YY"));
        assert_eq!(text(&mut viewer), "XX bar foo\nYY\n");
        // nothing is left ahead: the one before the cursor makes it a wrap
        assert!(matches!(viewer.search_ex(&params, true, false, false), SearchOutcome::WrapAvailable));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn replace_all_goes_from_the_cursor_to_the_end_as_one_undo() {
        let path = temp_file("replace-all.txt", b"a b a b a\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        viewer.cursor_at(2);
        let params = SearchParams { text: "a".into(), ..SearchParams::default() };
        assert_eq!(viewer.replace_rest(&params, "X"), Some(2));
        assert_eq!(text(&mut viewer), "a b X b X\n");
        assert_eq!(cursor_pos(&mut viewer), 9);
        // one step of the editor's undo takes it all back
        viewer.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(text(&mut viewer), "a b a b a\n");
        let missing = SearchParams { text: "zzz".into(), ..SearchParams::default() };
        assert_eq!(viewer.replace_rest(&missing, "X"), Some(0));
        // a replacement that holds the search itself does not loop
        viewer.cursor_at(0);
        let grown = SearchParams { text: "X".into(), ..SearchParams::default() };
        assert_eq!(viewer.replace_rest(&params, "XX"), Some(3));
        assert_eq!(text(&mut viewer), "XX b XX b XX\n");
        // what was put in place is not searched again: the next one is
        // searched from the end of it
        assert_eq!(cursor_pos(&mut viewer), 10);
        viewer.cursor_at(0);
        assert!(matches!(viewer.search_ex(&grown, true, false, false), SearchOutcome::Found));
        assert!(viewer.replace_match(&grown, "XY"));
        assert_eq!(cursor_pos(&mut viewer), 2);
        assert!(matches!(viewer.search_ex(&grown, true, false, false), SearchOutcome::Found));
        // the X right after it is its own match (`XX` was two of them)
        assert_eq!(cursor_pos(&mut viewer), 2);
        assert_eq!(text(&mut viewer), "XYX b XX b XX\n");
        assert!(viewer.replace_match(&grown, "XY"));
        assert!(matches!(viewer.search_ex(&grown, true, false, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 7);
        let broken = SearchParams { text: "[unclosed".into(), regex: true, ..SearchParams::default() };
        assert_eq!(viewer.replace_rest(&broken, "X"), None);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn replace_expands_the_groups_of_a_regular_expression() {
        let path = temp_file("replace-regex.txt", b"one two\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let params = SearchParams { text: r"(\w+) (\w+)".into(), regex: true, ..SearchParams::default() };
        assert!(matches!(viewer.search_ex(&params, true, false, false), SearchOutcome::Found));
        assert_eq!(viewer.match_and_replacement(&params, "$2 $1"), Some(("one two".into(), "two one".into())));
        assert!(viewer.replace_match(&params, "$2 $1"));
        assert_eq!(text(&mut viewer), "two one\n");

        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn editor_search_forward_backward_flags_and_wrap() {
        let path = temp_file("find.txt", b"foo bar fooBAR Foo foo\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let mut grid = Grid::new(80, 12);
        viewer.tick();
        viewer.paint(&mut grid);

        // Case-insensitive whole word "foo": matches at 0, 15, 19 (not 8 inside fooBAR)
        let params = SearchParams { text: "foo".into(), case_sensitive: false, whole_words: true, regex: false, fuzzy: false };
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 0);
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 15);
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 19);
        // End of file: asks to wrap, then wraps to 0.
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::WrapAvailable));
        assert!(matches!(viewer.search(&params, true, true), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 0);
        // Backward from 0: asks to wrap, then wraps to 19, then steps back to 15.
        assert!(matches!(viewer.search(&params, false, false), SearchOutcome::WrapAvailable));
        assert!(matches!(viewer.search(&params, false, true), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 19);
        assert!(matches!(viewer.search(&params, false, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 15);

        // Case-sensitive + regex: "F[a-z]+" matches only "Foo" at 15.
        let regex_params = SearchParams { text: "F[a-z]+".into(), case_sensitive: true, whole_words: false, regex: true, fuzzy: false };
        assert!(matches!(viewer.search(&regex_params, true, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 15);

        // Missing query returns NotFound.
        let missing = SearchParams { text: "missing".into(), ..SearchParams::default() };
        assert!(matches!(viewer.search(&missing, true, false), SearchOutcome::NotFound));

        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn f3_searches_a_read_only_file() {
        let path = temp_file("view.txt", b"alpha beta\ngamma alpha\n");
        let mut viewer = Viewer::open(&path).unwrap();
        let mut grid = Grid::new(80, 12);
        viewer.tick();
        viewer.paint(&mut grid);
        assert!(matches!(viewer.key(key(KeyCode::F(7))), Outcome::Search), "F7 opens the search in the viewer");
        assert!(matches!(viewer.key(KeyEvent::new(KeyCode::F(7), KeyModifiers::SHIFT)), Outcome::SearchNext));
        assert!(matches!(viewer.key(KeyEvent::new(KeyCode::F(7), KeyModifiers::ALT)), Outcome::SearchPrev));
        // a picture or a document (shown by Som) has nothing to search
        let mut film = Viewer::empty("film.mkv");
        assert!(matches!(film.key(key(KeyCode::F(7))), Outcome::Open));

        let params = SearchParams { text: "alpha".into(), ..SearchParams::default() };
        let plain = grid.cell_mut(0, 1).unwrap().clone();
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 0);
        viewer.paint(&mut grid);
        // the match is highlighted, and it is still the viewer: nothing to save
        assert_ne!(grid.cell_mut(0, 1).unwrap().bg, plain.bg, "the first match on the screen");
        assert_ne!(grid.cell_mut(6, 2).unwrap().bg, plain.bg, "the other match on the screen");
        assert!(!viewer.modified() && !viewer.edit);
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::Found));
        assert_eq!(cursor_pos(&mut viewer), 17);
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::WrapAvailable));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn editor_search_all_and_word_at_cursor() {
        let path = temp_file("all.txt", b"first target\nsecond line\nthird target\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let mut grid = Grid::new(80, 12);
        viewer.tick();
        viewer.paint(&mut grid);
        // Move cursor onto "first"
        let (word, sel) = viewer.word_and_selection();
        assert_eq!(word, "first");
        assert_eq!(sel, "");

        let params = SearchParams { text: "target".into(), ..SearchParams::default() };
        let all = viewer.search_all(&params).unwrap().expect("matches");
        assert_eq!(all.matches.len(), 2);
        assert!(all.menu.entries[0].text.contains("1 \u{2502} first target"));
        assert!(all.menu.entries[1].text.contains("3 \u{2502} third target"));
        viewer.jump_to_match(all.matches[1].0, all.matches[1].1, &params);
        assert_eq!(cursor_pos(&mut viewer), all.matches[1].0);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Where the active search match is in the editor (`pos`, `len`).
    fn match_range(viewer: &mut Viewer) -> Option<(usize, usize)> {
        let range = viewer.editor.as_mut().unwrap().session().editor().active_window().current_search_match_range()?;
        Some((range.start, range.len()))
    }

    /// The line of every entry of the `All` list, with the match jumped to
    /// by the last one chosen left out.
    fn all_lines(viewer: &mut Viewer, params: &SearchParams) -> Vec<String> {
        let all = viewer.search_all(params).unwrap().expect("matches");
        all.menu.entries.iter().map(|e| e.text.clone()).collect()
    }

    #[test]
    fn fuzzy_search_ignores_accents_ligatures_and_width() {
        let path = temp_file("fuzzy.txt", "caf\u{e9} \u{fb01}le \u{ff2f}\u{ff2b} ok\n".as_bytes());
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let plain = SearchParams { text: "cafe".into(), ..SearchParams::default() };
        assert!(matches!(viewer.search(&plain, true, false), SearchOutcome::NotFound), "without the fuzzy search the accents matter");
        let params = SearchParams { text: "cafe".into(), fuzzy: true, ..SearchParams::default() };
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::Found));
        assert_eq!(match_range(&mut viewer), Some((0, 5)), "caf\u{e9} as it is in the file");
        assert_eq!(viewer.match_and_replacement(&params, "X"), Some(("caf\u{e9}".into(), "X".into())));
        assert!(viewer.replace_match(&params, "X"));
        assert_eq!(text(&mut viewer), "X \u{fb01}le \u{ff2f}\u{ff2b} ok\n");
        // a ligature is its letters, a fullwidth letter the plain one
        let ligature = SearchParams { text: "file".into(), fuzzy: true, ..SearchParams::default() };
        assert!(matches!(viewer.search_ex(&ligature, true, false, false), SearchOutcome::Found));
        assert_eq!(match_range(&mut viewer), Some((2, 5)), "\u{fb01}le");
        let width = SearchParams { text: "ok".into(), fuzzy: true, ..SearchParams::default() };
        assert!(matches!(viewer.search_ex(&width, true, false, false), SearchOutcome::Found));
        assert_eq!(match_range(&mut viewer), Some((8, 6)), "\u{ff2f}\u{ff2b}, not the plain ok after it");
        // the case matters when asked: the fullwidth capitals only
        let exact = SearchParams { text: "OK".into(), fuzzy: true, case_sensitive: true, ..SearchParams::default() };
        assert!(matches!(viewer.search_ex(&exact, true, false, false), SearchOutcome::Found));
        assert_eq!(match_range(&mut viewer), Some((8, 6)));
        assert_eq!(viewer.match_and_replacement(&exact, "!"), Some(("\u{ff2f}\u{ff2b}".into(), "!".into())));
        // backward too: a match that begins inside a ligature takes the whole of it
        let inner = SearchParams { text: "ile".into(), fuzzy: true, ..SearchParams::default() };
        assert!(matches!(viewer.search_ex(&inner, false, false, false), SearchOutcome::Found));
        assert_eq!(match_range(&mut viewer), Some((2, 5)), "\u{fb01}le");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn fuzzy_search_whole_words_and_replace_all() {
        let path = temp_file("fuzzy-words.txt", b"cat catalog\ncat\n");
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let word = SearchParams { text: "cat".into(), fuzzy: true, whole_words: true, ..SearchParams::default() };
        assert!(matches!(viewer.search(&word, true, false), SearchOutcome::Found));
        assert_eq!(match_range(&mut viewer), Some((0, 3)));
        // the next whole word is on the second line, not the start of "catalog"
        assert!(matches!(viewer.search_ex(&word, true, false, true), SearchOutcome::Found));
        assert_eq!(match_range(&mut viewer), Some((12, 3)));
        let part = SearchParams { text: "cat".into(), fuzzy: true, ..SearchParams::default() };
        viewer.cursor_at(0);
        assert_eq!(viewer.replace_rest(&part, "dog"), Some(3));
        assert_eq!(text(&mut viewer), "dog dogalog\ndog\n");
        // All lists a line per match, numbered
        let all = SearchParams { text: "dog".into(), fuzzy: true, ..SearchParams::default() };
        assert_eq!(all_lines(&mut viewer, &all), vec!["1 \u{2502} dog dogalog", "1 \u{2502} dog dogalog", "2 \u{2502} dog"]);
        let none = SearchParams { text: "cat".into(), fuzzy: true, ..SearchParams::default() };
        assert!(viewer.search_all(&none).unwrap().is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn regular_expressions_win_over_the_fuzzy_search() {
        let path = temp_file("fuzzy-regex.txt", "caf\u{e9}\n".as_bytes());
        let mut viewer = Viewer::open_edit(&path).unwrap();
        let params = SearchParams { text: "caf.".into(), fuzzy: true, regex: true, case_sensitive: true, ..SearchParams::default() };
        assert!(matches!(viewer.search(&params, true, false), SearchOutcome::Found), "a regular expression, not the literal text");
        assert_eq!(match_range(&mut viewer), Some((0, 5)));
        // a regular expression that does not compile is still reported
        let broken = SearchParams { text: "[unclosed".into(), fuzzy: true, regex: true, ..SearchParams::default() };
        assert!(matches!(viewer.search(&broken, true, false), SearchOutcome::InvalidRegex(_)));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn fuzzy_check_box_is_grey_while_regular_expressions_are_on() {
        let enabled = |dialog: &crate::dialog::Dialog| match dialog.items().iter().find(|i| matches!(i, crate::dialog::Item::Check { id: "fuzzy", .. })) {
            Some(crate::dialog::Item::Check { enabled, checked, .. }) => (*enabled, *checked),
            _ => panic!("no fuzzy check box"),
        };
        let params = SearchParams { text: "x".into(), fuzzy: true, ..SearchParams::default() };
        let mut dialog = search_dialog(&params, String::new(), String::new());
        assert_eq!(enabled(&dialog), (true, true));
        // Regular expressions on (Alt+E): the fuzzy search is grey, still checked
        assert!(matches!(dialog.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::ALT)), crate::dialog::Outcome::Open));
        assert_eq!(enabled(&dialog), (false, true));
        assert!(dialog.values().checked("regex") && dialog.values().checked("fuzzy"));
        // its hot key does nothing while it is grey
        assert!(matches!(dialog.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT)), crate::dialog::Outcome::Open));
        assert!(dialog.values().checked("fuzzy"));
        // Regular expressions off: back, with the state kept
        dialog.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::ALT));
        assert_eq!(enabled(&dialog), (true, true));
        dialog.key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT));
        assert!(!dialog.values().checked("fuzzy"));
        // the same in the Replace dialog
        let both = SearchParams { text: "x".into(), fuzzy: true, regex: true, ..SearchParams::default() };
        let dialog = replace_dialog(&both, "", String::new(), String::new());
        assert_eq!(enabled(&dialog), (false, true));
        std::fs::remove_dir_all(temp_file("fuzzy-dialog.txt", b"x").parent().unwrap()).unwrap();
    }
}
