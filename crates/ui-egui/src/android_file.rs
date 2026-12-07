//! The built-in file browser: every file dialog on a host with no system file picker (Android —
//! rfd has no backend there; the web keeps its own flow). Open, Save As, Export, Insert picture
//! and the Save-under-another-name answer are all served by it, answering exactly as the system
//! dialog would: the picked path goes to the same follow-up.
//!
//! A folder path field with Up one level and Home folder, the folder's subfolders and the files
//! of the chosen type, and a file name field. It only lists folders the user navigates to and
//! never reads a file: the picked path goes to the caller's follow-up. Navigation is clamped
//! inside the host's app-private storage ([`crate::Services::app_files_dir`]): *Up one level*
//! stops at the root's top, the home-folder button goes to the app's Documents folder, and a
//! typed pick outside the root is refused as not found. The desktop has no root and opens no
//! browser — its system dialogs answer, as before.
//!
//! Not cfg-gated: the module is keyed on the host's root (`app_files_dir`) rather than on the
//! target, so the path logic below is host-tested on every platform, like `android_storage`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{Align2, Context, FontId, Id, Order, Rect, Sense, pos2, vec2};

use crate::{SheetApp, i18n::Language, icons, theme::Tokens};

/// What a pick request waits for: once the browser answers, this runs the commands the system
/// dialog's answer would have run. An alias so the field that holds it (and the harnesses that
/// build one) do not spell out the whole boxed closure type.
pub(crate) type FollowUp = Box<dyn FnOnce(&mut SheetApp, PathBuf) + Send>;

/// How many directory entries are scanned before a folder is called truncated, and how many the
/// listing keeps.
const MAX_SCANNED: usize = 100_000;
const MAX_LISTED: usize = 5_000;

/// What a pick asks for, when the built-in browser serves it (a host with no system file dialog):
/// the kind, the title the caller shows and the file types.
pub(crate) enum BrowserRequest {
    /// Pick a file to open or import.
    Open { title: String, exts: Vec<String> },
    /// Pick where to save; `suggested` pre-fills the file name field.
    Save { title: String, suggested: String, exts: Vec<String> },
}

impl BrowserRequest {
    fn title(&self) -> &str {
        match self {
            BrowserRequest::Open { title, .. } | BrowserRequest::Save { title, .. } => title,
        }
    }

    /// OK's label, as the system dialog's would read.
    fn ok_label(&self) -> &'static str {
        match self {
            BrowserRequest::Open { .. } => "Open",
            BrowserRequest::Save { .. } => "Save",
        }
    }

    fn exts(&self) -> &[String] {
        match self {
            BrowserRequest::Open { exts, .. } | BrowserRequest::Save { exts, .. } => exts,
        }
    }
}

/// The roots the browser walks (the host's app-private storage, and shared storage when the host
/// offers it): navigation is clamped inside them.
pub(crate) struct Roots {
    /// The app-private root (`Services::app_files_dir`).
    pub app: PathBuf,
    /// Shared storage, entered only while Android's "All files access" grant holds; `None` until
    /// the host offers one (a later part).
    pub shared: Option<PathBuf>,
}

/// One subfolder or file in the listing.
#[derive(Clone, Debug)]
struct Entry {
    /// The name as shown (a name that isn't valid UTF-8 is shown with replacement characters).
    name: String,
    path: PathBuf,
    dir: bool,
}

/// A folder's subfolders (first) and files, by name.
#[derive(Debug, Default)]
struct Listing {
    entries: Vec<Entry>,
    /// The folder holds more than was listed.
    truncated: bool,
}

/// Whether `path` has one of `exts` (case-insensitive); `*` takes any file.
fn matches(path: &Path, exts: &[String]) -> bool {
    exts.iter().any(|e| e == "*")
        || path.extension().and_then(std::ffi::OsStr::to_str).is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// The subfolders and the files with one of `exts` in `dir`, at most `cap` of them, folders first
/// and each by name. Hidden entries (a leading dot) are left out; entries that can't be read are
/// skipped.
fn list_dir(dir: &Path, exts: &[String], cap: usize) -> std::io::Result<Listing> {
    let mut listing = Listing::default();
    for (i, item) in std::fs::read_dir(dir)?.enumerate() {
        if i >= MAX_SCANNED {
            listing.truncated = true;
            break;
        }
        let Ok(item) = item else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = item.path();
        // A symbolic link to a folder is a folder.
        let is_dir = match item.file_type() {
            Ok(t) if t.is_symlink() => std::fs::metadata(&path).is_ok_and(|m| m.is_dir()),
            Ok(t) => t.is_dir(),
            Err(_) => continue,
        };
        if !is_dir && !matches(&path, exts) {
            continue;
        }
        if listing.entries.len() >= cap {
            listing.truncated = true;
            break;
        }
        listing.entries.push(Entry { name, path, dir: is_dir });
    }
    listing.entries.sort_by_cached_key(|e| (!e.dir, e.name.to_lowercase()));
    Ok(listing)
}

/// "Up one level" from `dir`: the parent while both `dir` and its parent stay inside `root`, else
/// `None` — at the root's top, and for a `dir` the root doesn't contain. `Path::starts_with`
/// compares path components, so a sibling whose name shares the root's text is not inside it.
fn up_from(root: &Path, dir: &Path) -> Option<PathBuf> {
    match dir.parent() {
        Some(parent) if dir.starts_with(root) && parent.starts_with(root) => Some(parent.to_path_buf()),
        _ => None,
    }
}

/// Whether `p` is a folder the browser may open: under the app-private root, or under the shared
/// root when the host offers one.
fn inside_root(p: &Path, app_root: &Path, shared_root: Option<&Path>) -> bool {
    p.starts_with(app_root) || shared_root.is_some_and(|s| p.starts_with(s))
}

/// The app storage the browser starts in: its `Documents` folder when it exists, else the root.
pub(crate) fn app_start(roots: &Roots) -> PathBuf {
    let documents = roots.app.join("Documents");
    if documents.is_dir() { documents } else { roots.app.clone() }
}

/// What the user typed in a path field, as a path: relative to `dir`, or absolute (an absolute
/// pick replaces `dir`, and the root check then refuses it when it lands outside). `None` when
/// nothing was typed.
fn resolve(dir: &Path, typed: &str) -> Option<PathBuf> {
    let typed = typed.trim();
    if typed.is_empty() { None } else { Some(dir.join(typed)) }
}

/// A suggested save name reduced to one file name: a path's last component, a bare name itself,
/// surrounding space trimmed.
fn single_name(suggested: &str) -> String {
    let s = suggested.trim();
    Path::new(s).file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| s.to_string())
}

/// What OK (or Enter, or a double click) did.
#[derive(Debug, PartialEq)]
enum Step {
    /// The browser stays open (it moved to a folder, or has something to say).
    Stay,
    /// The file to open or save to.
    Pick(PathBuf),
}

/// A message under the listing.
#[derive(Clone, Debug, PartialEq)]
enum Note {
    None,
    NotFound(String),
    /// The file exists: the next OK replaces it.
    Replace(PathBuf),
    /// Shared storage needs Android's "All files access" before it can be browsed; the ask
    /// opened the system page where the user toggles it.
    Grant,
}

/// The open browser: what it asks for, where its answer goes, the folder it shows and its fields.
pub(crate) struct FileBrowser {
    request: BrowserRequest,
    /// Where the answer goes when it closes (the next logic pass reads it).
    send: Sender<Option<PathBuf>>,
    /// The roots navigation is clamped to.
    roots: Roots,
    dir: PathBuf,
    /// The folder field (edited by the user, applied on Enter).
    location: String,
    /// The file name field.
    name: String,
    listing: Result<Listing, String>,
    /// The highlighted entry.
    selected: Option<PathBuf>,
    note: Note,
    focus_name: bool,
}

impl FileBrowser {
    fn new(request: BrowserRequest, start: PathBuf, roots: Roots, send: Sender<Option<PathBuf>>) -> Self {
        let name = match &request {
            BrowserRequest::Save { suggested, .. } => single_name(suggested),
            _ => String::new(),
        };
        let mut b = FileBrowser {
            request,
            send,
            roots,
            dir: start.clone(),
            location: String::new(),
            name,
            listing: Ok(Listing::default()),
            selected: None,
            note: Note::None,
            focus_name: true,
        };
        b.navigate(start);
        b
    }

    fn exts(&self) -> &[String] {
        self.request.exts()
    }

    /// Show the folder `dir` (an unreadable folder shows why, and Up still works). A folder
    /// outside the browser's roots lands on the root's top instead.
    fn navigate(&mut self, dir: PathBuf) {
        let dir = self.clamped(dir);
        self.listing = list_dir(&dir, self.exts(), MAX_LISTED).map_err(|e| e.to_string());
        self.location = dir.to_string_lossy().into_owned();
        self.dir = dir;
        self.selected = None;
        self.note = Note::None;
    }

    /// The folder actually shown for `dir`: itself, or — when `dir` is outside the roots (a typed
    /// path, a jump) — the top of the root the browser is in.
    fn clamped(&self, dir: PathBuf) -> PathBuf {
        if self.inside_root(&dir) {
            return dir;
        }
        match self.roots.shared.as_deref() {
            Some(shared) if self.dir.starts_with(shared) => shared.to_path_buf(),
            _ => self.roots.app.clone(),
        }
    }

    /// Whether `p` is a folder this browser may open (under either of its roots).
    fn inside_root(&self, p: &Path) -> bool {
        inside_root(p, &self.roots.app, self.roots.shared.as_deref())
    }

    /// The root the browser is currently in: shared storage while it browses there, else the
    /// app-private root.
    fn current_root(&self) -> &Path {
        match self.roots.shared.as_deref() {
            Some(shared) if self.dir.starts_with(shared) => shared,
            _ => &self.roots.app,
        }
    }

    /// Where "Up one level" goes: the parent, clamped to the root the browser is in; `None` when
    /// there is nowhere up to go (the root's top).
    fn up_target(&self) -> Option<PathBuf> {
        up_from(self.current_root(), &self.dir)
    }

    fn up(&mut self) {
        if let Some(parent) = self.up_target() {
            self.navigate(parent);
        }
    }

    /// Where the home-folder button goes: the app's Documents folder when it exists, else the
    /// app root.
    fn home_target(&self) -> Option<PathBuf> {
        Some(app_start(&self.roots))
    }

    /// The "Shared storage" tap: enter the shared root's top while the host says the grant holds;
    /// otherwise stay where the browser is, with a note explaining the ask — Android never grants
    /// "All files access" silently. No shared root at all: nothing to enter, grant or not.
    fn open_shared(&mut self, granted: bool) -> bool {
        let Some(shared) = self.roots.shared.clone() else { return false };
        if !granted {
            self.note = Note::Grant;
            return false;
        }
        self.navigate(shared);
        true
    }

    /// OK: a highlighted folder is opened; otherwise the typed name is the pick. Save adds the
    /// chosen type's extension to a name without one and asks once more before replacing a file;
    /// Open wants a file that exists. A typed path outside the roots is refused as not found.
    fn accept(&mut self) -> Step {
        if let Some(dir) = self.selected.take().filter(|p| p.is_dir()) {
            self.navigate(dir);
            return Step::Stay;
        }
        let Some(mut path) = resolve(&self.dir, &self.name) else { return Step::Stay };
        // A typed pick outside both roots (an absolute path elsewhere) is not one this dialog may
        // take.
        if !self.inside_root(&path) {
            self.note = Note::NotFound(self.name.trim().to_string());
            return Step::Stay;
        }
        if path.is_dir() {
            self.name.clear();
            self.navigate(path);
            return Step::Stay;
        }
        if matches!(self.request, BrowserRequest::Open { .. }) {
            if path.is_file() {
                return Step::Pick(path);
            }
            self.note = Note::NotFound(self.name.trim().to_string());
            return Step::Stay;
        }
        if path.extension().is_none()
            && let Some(ext) = self.exts().first().filter(|e| e.as_str() != "*")
        {
            path.set_extension(ext);
        }
        if path.exists() && self.note != Note::Replace(path.clone()) {
            self.note = Note::Replace(path);
            return Step::Stay;
        }
        Step::Pick(path)
    }

    /// A click on an entry: highlight it, and a file's name goes into the file name field.
    fn select(&mut self, e: &Entry) {
        self.selected = Some(e.path.clone());
        if !e.dir {
            self.name = e.name.clone();
        }
        self.note = Note::None;
    }
}

/// The browser while it is open, the folder it showed last (where it opens next time), and the
/// answer waiting to be applied by the next logic pass.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) open: Option<Box<FileBrowser>>,
    pub(crate) last_dir: Option<PathBuf>,
    pub(crate) rx: Option<Receiver<Option<PathBuf>>>,
}

/// Open the browser at `start` for `request`, its navigation clamped to `roots`; the answer (or
/// `None`: cancelled) arrives on the receiver, which the next logic pass drains.
pub(crate) fn open_browser(request: BrowserRequest, start: PathBuf, roots: Roots) -> (Receiver<Option<PathBuf>>, Box<FileBrowser>) {
    let (send, recv) = channel();
    (recv, Box::new(FileBrowser::new(request, start, roots, send)))
}

/// Close the browser with this answer (`None`: cancelled); the pending follow-up takes it.
fn close(state: &mut State, picked: Option<PathBuf>) {
    let Some(b) = state.open.take() else { return };
    state.last_dir = Some(b.dir.clone());
    let _ = b.send.send(picked);
}

/// The browser closed without a pick (Escape, the Cancel button or the window's X).
pub(crate) fn cancel(app: &mut SheetApp) {
    close(&mut app.file_browser, None);
}

/// Draw the browser, if it is open (called from [`crate::dialogs`] with the other dialogs). It
/// sits above the app dialogs: its Escape closes it first, and the dialog below stays drawn.
pub(crate) fn show(app: &mut SheetApp, ctx: &Context) {
    let Some(mut b) = app.file_browser.open.take() else { return };
    let t = Tokens::get(ctx);
    let lang = app.ui.language;
    let title = lang.tr(b.request.title()).to_string();
    let mut done: Option<Option<PathBuf>> = None;
    let mut open = true;
    egui::Window::new(title)
        .id(Id::unique("builtin_file_browser"))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, -40.0))
        .order(Order::Foreground)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.set_width(620.0);
            done = body(ui, &mut b, &t, lang, &app.services);
        });
    if !open {
        done = Some(None);
    }
    app.file_browser.open = Some(b);
    if let Some(answer) = done {
        close(&mut app.file_browser, answer);
    }
}

/// The browser's contents; `Some` once it closes (`Some(None)`: cancelled).
fn body(ui: &mut egui::Ui, b: &mut FileBrowser, t: &Tokens, lang: Language, services: &crate::Services) -> Option<Option<PathBuf>> {
    let mut location_done = false;
    ui.horizontal(|ui| {
        if ui.button(lang.tr("Up one level")).clicked() {
            b.up();
        }
        if ui.button(lang.tr("Home folder")).clicked()
            && let Some(h) = b.home_target()
        {
            b.navigate(h);
        }
        let r = ui.add(egui::TextEdit::singleline(&mut b.location).desired_width(f32::INFINITY));
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            location_done = true;
            let typed = b.location.clone();
            if let Some(dir) = resolve(&b.dir, &typed) {
                b.navigate(dir);
            }
        }
    });
    ui.add_space(4.0);
    // Root switcher, drawn only where the host offers shared storage (Android): the browser walks
    // the app-private tree or shared storage, one root at a time. "Shared storage" without the
    // grant opens Android's settings page instead of navigating — the grant can never be taken
    // silently, and the tap re-checks it, so coming back from the page enters it at once.
    if let Some(shared) = b.roots.shared.clone() {
        let in_shared = b.dir.starts_with(&shared);
        ui.horizontal(|ui| {
            if ui.selectable_label(!in_shared, lang.tr("App files")).clicked()
                && in_shared
                && let Some(start) = b.home_target()
            {
                b.navigate(start);
            }
            let granted = services.shared_storage_granted.as_ref().is_some_and(|f| f());
            if ui.selectable_label(in_shared, lang.tr("Shared storage")).clicked()
                && !in_shared
                && !b.open_shared(granted)
                && let Some(ask) = &services.shared_storage_grant
            {
                ask();
            }
        });
        ui.add_space(4.0);
    }
    let mut pick = false;
    let mut go: Option<PathBuf> = None;
    let mut clicked: Option<Entry> = None;
    egui::Frame::NONE.fill(t.input_bg).stroke(egui::Stroke::new(1.0, t.input_border)).inner_margin(2.0).show(ui, |ui| {
        let entries: &[Entry] = b.listing.as_ref().map(|l| l.entries.as_slice()).unwrap_or(&[]);
        // An unreadable folder has its own message below; the hint is for a listing that came
        // back empty.
        let listed = b.listing.is_ok();
        egui::ScrollArea::vertical().id_salt("gridcraft_file_browser_list").max_height(300.0).show(ui, |ui| {
            if listed && entries.is_empty() {
                ui.add_space(60.0);
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new(lang.tr("No items to show.")).small().color(t.text_dim));
                });
            }
            for e in entries {
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                let resp = ui.interact(row, ui.scope_id().with(("gridcraft_file_browser_entry", &e.path)), Sense::click());
                if b.selected.as_ref() == Some(&e.path) {
                    ui.painter().rect_filled(row, 2.0, t.accent_soft);
                } else if resp.hovered() {
                    ui.painter().rect_filled(row, 2.0, t.hover);
                }
                let glyph = if e.dir { icons::Icon::Folder } else { icons::Icon::FileName };
                icons::paint(ui.painter(), Rect::from_center_size(pos2(row.min.x + 13.0, row.center().y), vec2(17.0, 17.0)), glyph, t.text_dim);
                ui.painter().with_clip_rect(row).text(
                    pos2(row.min.x + 30.0, row.center().y),
                    Align2::LEFT_CENTER,
                    &e.name,
                    FontId::proportional(14.0),
                    t.text,
                );
                if resp.double_clicked() {
                    if e.dir {
                        go = Some(e.path.clone());
                    } else {
                        clicked = Some(e.clone());
                        pick = true;
                    }
                } else if resp.clicked() {
                    clicked = Some(e.clone());
                }
            }
        });
    });
    if let Some(e) = clicked {
        b.select(&e);
    }
    if let Some(dir) = go {
        b.navigate(dir);
    }
    let message = match (&b.listing, &b.note) {
        (_, Note::NotFound(name)) => Some((lang.tr_fill("{name} was not found.", &[("name", name)]), t.accent)),
        (_, Note::Replace(p)) => {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let ok = lang.tr(b.request.ok_label()).to_string();
            Some((lang.tr_fill("{name} already exists. Choose {ok} again to replace it.", &[("name", &name), ("ok", &ok)]), t.accent))
        }
        (_, Note::Grant) => Some((
            lang.tr("To browse shared storage, allow GridCraft all-files access in Android's settings, then choose Shared storage again.")
                .to_string(),
            t.accent,
        )),
        (Err(e), _) => Some((lang.tr_fill("This folder cannot be read: {error}", &[("error", e)]), t.accent)),
        (Ok(l), _) if l.truncated => Some((lang.tr_fill("Showing the first {count} items.", &[("count", &l.entries.len().to_string())]), t.text_dim)),
        _ => None,
    };
    if let Some((text, color)) = message {
        ui.label(egui::RichText::new(text).color(color));
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label(lang.tr("File name"));
        // The name field takes what the label leaves.
        let width = (ui.available_width() - 160.0).max(120.0);
        let r = ui.add(egui::TextEdit::singleline(&mut b.name).desired_width(width));
        if b.focus_name {
            r.request_focus();
            b.focus_name = false;
        }
        if r.changed() {
            b.selected = None;
            b.note = Note::None;
        }
    });
    ui.add_space(8.0);
    let mut cancel = false;
    // Enter answers OK when the location field didn't just take it, as the app dialogs do.
    let enter = !location_done && ui.input(|i| i.key_pressed(egui::Key::Enter));
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui
            .add(egui::Button::new(egui::RichText::new(lang.tr(b.request.ok_label())).color(t.on_accent)).fill(t.accent).min_size(vec2(72.0, 24.0)))
            .clicked()
        {
            pick = true;
        }
        if ui.add(egui::Button::new(lang.tr("Cancel")).min_size(vec2(72.0, 24.0))).clicked() {
            cancel = true;
        }
    });
    if cancel {
        return Some(None);
    }
    if (pick || enter)
        && let Step::Pick(path) = b.accept()
    {
        return Some(Some(path));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::TryRecvError;

    use super::*;
    use crate::{Services, SheetApp};
    use gridcraft_engine::Session;

    /// An open request over one workbook type.
    fn open_request() -> BrowserRequest {
        BrowserRequest::Open { title: "Open".into(), exts: vec!["xlsx".into()] }
    }

    /// A save request pre-filling `suggested` and choosing from `exts`.
    fn save_request(suggested: &str, exts: &[&str]) -> BrowserRequest {
        BrowserRequest::Save { title: "Save".into(), suggested: suggested.into(), exts: exts.iter().map(|e| e.to_string()).collect() }
    }

    /// A browser over `root`, starting at it, with a sender the tests answer through.
    fn browser(root: &Path, request: BrowserRequest) -> FileBrowser {
        let (send, _rx) = channel();
        FileBrowser::new(request, root.to_path_buf(), Roots { app: root.to_path_buf(), shared: None }, send)
    }

    /// An entry under `root`: a name, whether it is a folder.
    fn entry(root: &Path, name: &str, dir: bool) -> Entry {
        Entry { name: name.into(), path: root.join(name), dir }
    }

    fn write_file(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"x").unwrap();
        path
    }

    fn state_of(rx: Receiver<Option<PathBuf>>, b: Box<FileBrowser>) -> State {
        State { open: Some(b), last_dir: None, rx: Some(rx) }
    }

    // ---- listing ----

    #[test]
    fn listing_orders_folders_first_then_files_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir(root.join("beta")).unwrap();
        std::fs::create_dir(root.join("alpha")).unwrap();
        write_file(root, "z.xlsx");
        write_file(root, "a.xlsx");
        let listing = list_dir(root, &["xlsx".into()], 100).unwrap();
        let names: Vec<(&str, bool)> = listing.entries.iter().map(|e| (e.name.as_str(), e.dir)).collect();
        // Folders before files, each group by name — a relation, not the listing's chosen order.
        assert!(names[0].1 && names[1].1, "the folders come first: {names:?}");
        assert!(names[0].0 == "alpha" && names[1].0 == "beta", "folders sort by name: {names:?}");
        assert!(!names[2].1 && !names[3].1, "the files follow: {names:?}");
        assert!(names[2].0 == "a.xlsx" && names[3].0 == "z.xlsx", "files sort by name: {names:?}");
        assert!(!listing.truncated);
    }

    #[test]
    fn listing_shows_only_files_with_a_listed_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, "keep.xlsx");
        write_file(root, "skip.md");
        std::fs::create_dir(root.join("sub")).unwrap();
        let listing = list_dir(root, &["xlsx".into()], 100).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"keep.xlsx"), "the listed type shows: {names:?}");
        assert!(names.contains(&"sub"), "folders always show: {names:?}");
        assert!(!names.contains(&"skip.md"), "other types stay out: {names:?}");
    }

    #[test]
    fn listing_star_extension_lists_every_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, "a.xlsx");
        write_file(root, "b.md");
        let listing = list_dir(root, &["*".into()], 100).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"a.xlsx") && names.contains(&"b.md"), "`*` takes any file: {names:?}");
    }

    #[test]
    fn listing_skips_hidden_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_file(root, ".hidden.xlsx");
        write_file(root, "shown.xlsx");
        std::fs::create_dir(root.join(".hidfolder")).unwrap();
        let listing = list_dir(root, &["xlsx".into()], 100).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["shown.xlsx"], "leading-dot entries are left out: {names:?}");
    }

    #[test]
    fn listing_stops_at_the_cap_and_reports_truncation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for name in ["a.xlsx", "b.xlsx", "c.xlsx", "d.xlsx"] {
            write_file(root, name);
        }
        let listing = list_dir(root, &["xlsx".into()], 3).unwrap();
        assert!(listing.entries.len() <= 3, "the cap holds: {}", listing.entries.len());
        assert!(listing.truncated, "a fuller folder says so");
    }

    // ---- navigation clamping ----

    #[test]
    fn up_from_moves_to_the_parent_inside_the_root() {
        let root = Path::new("/data/user/0/app/files");
        let dir = root.join("Documents");
        assert_eq!(up_from(root, &dir), Some(root.to_path_buf()), "Up walks inside the root");
    }

    #[test]
    fn up_from_stops_at_the_root_top() {
        let root = Path::new("/data/user/0/app/files");
        assert_eq!(up_from(root, root), None, "no folder above the root's top");
    }

    #[test]
    fn up_from_refuses_a_sibling_that_shares_the_roots_text() {
        let root = Path::new("/data/user/0/app/files");
        // `files-extra` starts with the root's text but is not inside it.
        assert_eq!(up_from(root, Path::new("/data/user/0/app/files-extra/Documents")), None, "a sibling is not inside the root");
    }

    #[test]
    fn app_start_uses_documents_when_it_exists() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("Documents")).unwrap();
        let roots = Roots { app: tmp.path().to_path_buf(), shared: None };
        assert_eq!(app_start(&roots), tmp.path().join("Documents"), "the browser starts in Documents");
    }

    #[test]
    fn app_start_falls_back_to_the_root_without_documents() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = Roots { app: tmp.path().to_path_buf(), shared: None };
        assert_eq!(app_start(&roots), tmp.path().to_path_buf(), "no Documents: start at the root");
    }

    #[test]
    fn suggested_reduces_to_a_single_file_name() {
        assert_eq!(single_name("/a/b/Book1.xlsx"), "Book1.xlsx", "a path reduces to its file name");
        assert_eq!(single_name("Book1"), "Book1", "a bare name is kept");
        assert_eq!(single_name("  Book2.xlsx  "), "Book2.xlsx", "surrounding space is trimmed");
    }

    // ---- accept ----

    #[test]
    fn open_picks_an_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let file = write_file(root, "sheet.xlsx");
        let mut b = browser(root, open_request());
        b.name = "sheet.xlsx".into();
        assert_eq!(b.accept(), Step::Pick(file), "an existing file is the pick");
    }

    #[test]
    fn open_refuses_a_name_that_does_not_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let mut b = browser(tmp.path(), open_request());
        b.name = "ghost.xlsx".into();
        assert_eq!(b.accept(), Step::Stay, "Open wants a file that exists");
        assert!(matches!(b.note, Note::NotFound(_)), "and says it was not found: {:?}", b.note);
    }

    #[test]
    fn open_walks_into_a_selected_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let sub = root.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let mut b = browser(root, open_request());
        b.select(&entry(root, "sub", true));
        assert_eq!(b.accept(), Step::Stay, "a folder is opened, not picked");
        assert_eq!(b.dir, sub, "the browser moved into the folder");
    }

    #[test]
    fn save_adds_the_chosen_extension_to_a_bare_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut b = browser(root, save_request("report", &["xlsx"]));
        assert_eq!(b.name, "report", "a Save pre-fills its suggested name");
        assert_eq!(b.accept(), Step::Pick(root.join("report.xlsx")), "the chosen type is appended");
    }

    #[test]
    fn save_keeps_an_extension_the_user_typed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut b = browser(root, save_request("report", &["xlsx"]));
        b.name = "report.csv".into();
        assert_eq!(b.accept(), Step::Pick(root.join("report.csv")), "a typed extension is kept");
    }

    #[test]
    fn save_asks_before_replacing_an_existing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let file = write_file(root, "existing.xlsx");
        let mut b = browser(root, save_request("existing", &["xlsx"]));
        b.name = "existing.xlsx".into();
        assert_eq!(b.accept(), Step::Stay, "the first OK asks");
        assert_eq!(b.note, Note::Replace(file.clone()), "naming the file it would replace");
        assert_eq!(b.accept(), Step::Pick(file), "the second OK saves");
    }

    #[test]
    fn a_typed_path_outside_the_root_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // An absolute path the root does not contain: join replaces, so this is the typed pick.
        let outside = root.parent().unwrap().join("elsewhere").join("ghost.xlsx");
        let mut b = browser(root, open_request());
        b.name = outside.to_string_lossy().into_owned();
        assert_eq!(b.accept(), Step::Stay, "a path outside the root is not this dialog's to take");
        assert!(matches!(b.note, Note::NotFound(_)), "refused as not found: {:?}", b.note);
    }

    #[test]
    fn select_highlights_a_folder_and_fills_a_files_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut b = browser(root, open_request());
        b.select(&entry(root, "photos", true));
        assert_eq!(b.selected, Some(root.join("photos")), "a folder is highlighted");
        assert!(b.name.is_empty(), "a folder's name does not fill the field");
        b.select(&entry(root, "pic.png", false));
        assert_eq!(b.selected, Some(root.join("pic.png")));
        assert_eq!(b.name, "pic.png", "a file's name goes into the field");
    }

    // ---- browser navigation ----

    #[test]
    fn navigating_outside_the_roots_lands_on_the_root_top() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let mut b = browser(&root, open_request());
        let outside = root.parent().unwrap().to_path_buf();
        b.navigate(outside);
        assert_eq!(b.dir, root, "a jump outside the roots lands on the root's top");
    }

    #[test]
    fn up_goes_nowhere_at_the_root_top() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let b = browser(&root, open_request());
        assert_eq!(b.up_target(), None, "the root's top has no parent to show");
    }

    #[test]
    fn home_folder_goes_to_the_documents_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir(root.join("Documents")).unwrap();
        let mut b = browser(&root, open_request());
        b.navigate(root.join("Elsewhere"));
        assert_eq!(b.home_target(), Some(root.join("Documents")), "the home button goes to Documents");
    }

    // ---- shared storage ----

    /// A browser over two roots (app-private and shared), starting at the app root.
    fn browser_with_shared(app_root: &Path, shared: &Path, request: BrowserRequest) -> FileBrowser {
        let (send, _rx) = channel();
        FileBrowser::new(request, app_root.to_path_buf(), Roots { app: app_root.to_path_buf(), shared: Some(shared.to_path_buf()) }, send)
    }

    #[test]
    fn a_pick_carries_the_hosts_shared_root_into_the_browser() {
        let app_tmp = tempfile::tempdir().unwrap();
        let shared_tmp = tempfile::tempdir().unwrap();
        let shared = shared_tmp.path().to_path_buf();
        let mut app = SheetApp::new(
            Session::new(),
            Services { app_files_dir: Some(app_tmp.path().to_path_buf()), shared_storage_root: Some(shared.clone()), ..Services::default() },
        );
        app.open_browser_pick(open_request(), counting_follow(Arc::new(AtomicUsize::new(0))));
        let b = app.file_browser.open.as_ref().unwrap();
        assert_eq!(b.roots.shared.as_deref(), Some(shared.as_path()), "the browser carries the host's shared root");
    }

    #[test]
    fn shared_storage_enters_when_the_grant_holds() {
        let app_tmp = tempfile::tempdir().unwrap();
        let shared_tmp = tempfile::tempdir().unwrap();
        let shared = shared_tmp.path().to_path_buf();
        let mut b = browser_with_shared(app_tmp.path(), &shared, open_request());
        assert!(b.open_shared(true), "with the grant the tap enters");
        assert_eq!(b.dir, shared, "and lands at the shared root's top");
        assert_eq!(b.note, Note::None, "and says nothing");
    }

    #[test]
    fn shared_storage_asks_when_the_grant_does_not_hold() {
        let app_tmp = tempfile::tempdir().unwrap();
        let shared_tmp = tempfile::tempdir().unwrap();
        let shared = shared_tmp.path().to_path_buf();
        let mut b = browser_with_shared(app_tmp.path(), &shared, open_request());
        let before = b.dir.clone();
        assert!(!b.open_shared(false), "without the grant the tap stays");
        assert_eq!(b.dir, before, "where the browser was");
        assert!(matches!(b.note, Note::Grant), "with the ask explained: {:?}", b.note);
    }

    #[test]
    fn a_path_inside_shared_storage_is_walkable_independent_of_the_grant() {
        let app_tmp = tempfile::tempdir().unwrap();
        let shared_tmp = tempfile::tempdir().unwrap();
        let shared = shared_tmp.path();
        std::fs::create_dir_all(shared.join("sub")).unwrap();
        write_file(&shared.join("sub"), "sheet.xlsx");
        let mut b = browser_with_shared(app_tmp.path(), shared, open_request());
        // The grant gates the switcher tap, not the clamp: a path inside the shared root is
        // walkable and pickable whether or not the grant holds.
        b.navigate(shared.join("sub"));
        assert_eq!(b.dir, shared.join("sub"), "the clamp admits a path inside the shared root");
        b.name = "sheet.xlsx".into();
        assert_eq!(b.accept(), Step::Pick(shared.join("sub").join("sheet.xlsx")), "and a file there is the pick");
    }

    #[test]
    fn up_stays_inside_the_shared_root() {
        let app_tmp = tempfile::tempdir().unwrap();
        let shared_tmp = tempfile::tempdir().unwrap();
        let shared = shared_tmp.path().to_path_buf();
        std::fs::create_dir_all(shared.join("sub")).unwrap();
        let mut b = browser_with_shared(app_tmp.path(), &shared, open_request());
        b.open_shared(true);
        b.navigate(shared.join("sub"));
        assert_eq!(b.up_target(), Some(shared.clone()), "Up from inside shared stops at the shared root's top");
        b.up();
        assert_eq!(b.dir, shared, "and reaches it");
        assert_eq!(b.up_target(), None, "with nowhere further up");
    }

    // ---- state and the answer channel ----

    #[test]
    fn close_answers_the_receiver_and_remembers_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (rx, b) = open_browser(open_request(), tmp.path().to_path_buf(), Roots { app: tmp.path().to_path_buf(), shared: None });
        let shown = b.dir.clone();
        let mut st = state_of(rx, b);
        close(&mut st, Some(tmp.path().join("f.xlsx")));
        assert_eq!(st.rx.as_mut().unwrap().try_recv(), Ok(Some(tmp.path().join("f.xlsx"))), "the answer arrives");
        assert!(st.open.is_none(), "the browser is gone");
        assert_eq!(st.last_dir, Some(shown), "the folder it showed is remembered");
    }

    #[test]
    fn a_cancel_answers_none() {
        let tmp = tempfile::tempdir().unwrap();
        let (rx, b) = open_browser(open_request(), tmp.path().to_path_buf(), Roots { app: tmp.path().to_path_buf(), shared: None });
        let mut st = state_of(rx, b);
        close(&mut st, None);
        assert_eq!(st.rx.as_mut().unwrap().try_recv(), Ok(None), "a cancel answers nothing");
    }

    #[test]
    fn closing_twice_answers_only_once() {
        let tmp = tempfile::tempdir().unwrap();
        let (rx, b) = open_browser(open_request(), tmp.path().to_path_buf(), Roots { app: tmp.path().to_path_buf(), shared: None });
        let mut st = state_of(rx, b);
        close(&mut st, Some(PathBuf::from("a.xlsx")));
        close(&mut st, Some(PathBuf::from("b.xlsx")));
        assert_eq!(st.rx.as_mut().unwrap().try_recv(), Ok(Some(PathBuf::from("a.xlsx"))), "the first answer stands");
        // The sender died with the browser; a message from a second close would still arrive
        // before that, so `Disconnected` proves the second close sent nothing.
        assert!(matches!(st.rx.as_mut().unwrap().try_recv(), Err(TryRecvError::Disconnected)), "the second close is a no-op");
    }

    #[test]
    fn a_dropped_browser_disconnects_the_receiver() {
        let tmp = tempfile::tempdir().unwrap();
        let (rx, b) = open_browser(open_request(), tmp.path().to_path_buf(), Roots { app: tmp.path().to_path_buf(), shared: None });
        let mut st = state_of(rx, b);
        drop(st.open.take().unwrap());
        assert!(matches!(st.rx.as_mut().unwrap().try_recv(), Err(TryRecvError::Disconnected)), "a dropped sender disconnects");
    }

    // ---- the pending pick ----

    fn app_with_root(root: PathBuf) -> SheetApp {
        SheetApp::new(Session::new(), Services { app_files_dir: Some(root), ..Services::default() })
    }

    fn counting_follow(hits: Arc<AtomicUsize>) -> FollowUp {
        Box::new(move |_app, _path| {
            hits.fetch_add(1, Ordering::SeqCst);
        })
    }

    #[test]
    fn a_pick_opens_the_browser_and_records_its_follow_up() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_root(tmp.path().to_path_buf());
        let hits = Arc::new(AtomicUsize::new(0));
        app.open_browser_pick(open_request(), counting_follow(hits.clone()));
        assert!(app.file_browser.open.is_some(), "the browser opens");
        assert!(app.file_browser.rx.is_some(), "its answer has a way home");
        assert!(app.pending_follow.is_some(), "the follow-up waits");
        assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing runs before an answer");
    }

    #[test]
    fn the_answer_runs_the_follow_up_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let mut app = app_with_root(root.clone());
        let hits = Arc::new(AtomicUsize::new(0));
        let picked = root.join("sheet.xlsx");
        app.open_browser_pick(open_request(), counting_follow(hits.clone()));
        close(&mut app.file_browser, Some(picked.clone()));
        app.poll_file_browser();
        assert_eq!(hits.load(Ordering::SeqCst), 1, "the answer runs the follow-up");
        app.poll_file_browser();
        assert_eq!(hits.load(Ordering::SeqCst), 1, "a second pass cannot replay it");
    }

    #[test]
    fn a_cancelled_pick_runs_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_root(tmp.path().to_path_buf());
        let hits = Arc::new(AtomicUsize::new(0));
        app.open_browser_pick(open_request(), counting_follow(hits.clone()));
        close(&mut app.file_browser, None);
        app.poll_file_browser();
        assert_eq!(hits.load(Ordering::SeqCst), 0, "a cancel runs nothing");
        assert!(app.pending_follow.is_none(), "and drops the follow-up");
    }

    #[test]
    fn a_dropped_browser_drops_the_pending_follow_up() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_root(tmp.path().to_path_buf());
        let hits = Arc::new(AtomicUsize::new(0));
        app.open_browser_pick(open_request(), counting_follow(hits.clone()));
        app.file_browser.open = None;
        app.poll_file_browser();
        assert_eq!(hits.load(Ordering::SeqCst), 0, "nothing runs");
        assert!(app.pending_follow.is_none(), "the sender's death clears the wait");
        assert!(app.file_browser.rx.is_none(), "and the dead receiver goes with it");
    }

    #[test]
    fn a_pick_without_a_root_opens_no_browser() {
        let mut app = SheetApp::new(Session::new(), Services::default());
        let hits = Arc::new(AtomicUsize::new(0));
        app.open_browser_pick(open_request(), counting_follow(hits.clone()));
        assert!(app.file_browser.open.is_none(), "no root: no browser, as on the desktop");
        assert!(app.pending_follow.is_none(), "and nothing waits");
    }
}
