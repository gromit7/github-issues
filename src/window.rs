use crate::{github, update};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    io,
    mem::zeroed,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    ptr::{null, null_mut},
    sync::mpsc,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::{
            DRAWITEMSTRUCT, EM_LIMITTEXT, EM_SETCUEBANNER, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED,
        },
        HiDpi::*,
        WindowsAndMessaging::*,
    },
};

const REPO: usize = 100;
const OPEN: usize = 101;
const AUTH: usize = 102;
const CLOSED: usize = 103;
const ZOOM_OUT: usize = 104;
const ZOOM_IN: usize = 105;
const AUTO: usize = 106;
const UPDATE: usize = 107;
const LIST: usize = 108;
const BACK: usize = 109;
const BROWSER: usize = 110;
const DETAIL: usize = 111;
const STATUS: usize = 112;
const NOTICE: usize = 113;
const IDS: std::ops::RangeInclusive<usize> = REPO..=NOTICE;
const BG: u32 = 0x231911;
const SURFACE: u32 = 0x382a1d;
const TEXT: u32 = 0xf3e9de;
const ACCENT: u32 = 0xbde071;

fn brush(color: u32) -> HBRUSH {
    static BG_BRUSH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    static SURFACE_BRUSH: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *if color == BG {
        &BG_BRUSH
    } else {
        &SURFACE_BRUSH
    }
    .get_or_init(|| unsafe { CreateSolidBrush(color) as usize }) as HBRUSH
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    repo: String,
    zoom: i32,
    auth: bool,
    closed: bool,
    auto: bool,
    width: i32,
    height: i32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            repo: String::new(),
            zoom: 100,
            auth: false,
            closed: false,
            auto: true,
            width: 430,
            height: 465,
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|dir| PathBuf::from(dir).join("GitHub Issues/settings.json"))
}

impl Settings {
    fn load() -> Self {
        settings_path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        if let Some(path) = settings_path() {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
                if let Ok(bytes) = serde_json::to_vec_pretty(self) {
                    let _ = std::fs::write(path, bytes);
                }
            }
        }
    }
}

enum Event {
    Issues(Result<Vec<github::Issue>, String>),
    Comments(u64, Result<Vec<github::Comment>, String>),
    Update(Result<Option<update::Release>, String>),
    Install(Result<(), String>),
}

struct App {
    hwnd: HWND,
    font: HFONT,
    settings: Settings,
    active_repo: String,
    issues: Vec<github::Issue>,
    selected: Option<usize>,
    detail_generation: u64,
    release: Option<update::Release>,
    sender: mpsc::Sender<Event>,
    events: mpsc::Receiver<Event>,
    next_update: std::time::Instant,
    update_busy: bool,
    manual_check: bool,
    last_update_error: Option<&'static str>,
    notice_until: Option<std::time::Instant>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .map(|unit| if unit == 0 { 0xfffd } else { unit })
        .chain([0])
        .collect()
}

fn child(hwnd: HWND, id: usize) -> HWND {
    unsafe { GetDlgItem(hwnd, id as i32) }
}

fn text(hwnd: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn set_text(hwnd: HWND, value: &str) {
    unsafe {
        SetWindowTextW(hwnd, wide(value).as_ptr());
    }
}

fn send(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { SendMessageW(hwnd, message, wparam, lparam) }
}

fn checked(hwnd: HWND) -> bool {
    send(hwnd, BM_GETCHECK, 0, 0) == 1
}

fn set_check(hwnd: HWND, enabled: bool) {
    send(hwnd, BM_SETCHECK, usize::from(enabled), 0);
}

fn enable(hwnd: HWND, enabled: bool) {
    unsafe {
        windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow(hwnd, i32::from(enabled));
    }
}

impl App {
    fn create(hwnd: HWND, settings: Settings) -> io::Result<Self> {
        let button = "BUTTON";
        for (id, class, caption, extra) in [
            (REPO, "EDIT", "", ES_AUTOHSCROLL as u32 | WS_BORDER),
            (OPEN, button, "Открыть", 0),
            (
                AUTH,
                button,
                "Вход через GitHub CLI",
                BS_AUTOCHECKBOX as u32,
            ),
            (CLOSED, button, "С закрытыми", BS_AUTOCHECKBOX as u32),
            (ZOOM_OUT, button, "−", 0),
            (ZOOM_IN, button, "+", 0),
            (AUTO, button, "Автообновление", BS_AUTOCHECKBOX as u32),
            (UPDATE, button, "Обновления", 0),
            (
                LIST,
                "LISTBOX",
                "",
                (LBS_NOTIFY | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32 | WS_VSCROLL,
            ),
            (BACK, button, "К списку", 0),
            (BROWSER, button, "Открыть на GitHub", 0),
            (
                DETAIL,
                "EDIT",
                "",
                (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32 | WS_BORDER | WS_VSCROLL,
            ),
            (STATUS, "STATIC", "", 0),
            (NOTICE, "STATIC", "", 0),
        ] {
            let control = unsafe {
                CreateWindowExW(
                    0,
                    wide(class).as_ptr(),
                    wide(caption).as_ptr(),
                    WS_CHILD
                        | WS_TABSTOP
                        | extra
                        | if class == "BUTTON" && extra == 0 {
                            BS_OWNERDRAW as u32
                        } else {
                            0
                        },
                    0,
                    0,
                    0,
                    0,
                    hwnd,
                    id as _,
                    GetModuleHandleW(null()),
                    null(),
                )
            };
            if control.is_null() {
                return Err(io::Error::last_os_error());
            }
        }
        set_text(child(hwnd, REPO), &settings.repo);
        send(child(hwnd, REPO), EM_LIMITTEXT, 201, 0);
        send(
            child(hwnd, REPO),
            EM_SETCUEBANNER,
            1,
            wide("владелец/репозиторий").as_ptr() as LPARAM,
        );
        set_check(child(hwnd, AUTH), settings.auth);
        set_check(child(hwnd, CLOSED), settings.closed);
        set_check(child(hwnd, AUTO), settings.auto);
        let (sender, events) = mpsc::channel();
        let mut app = Self {
            hwnd,
            settings,
            font: null_mut(),
            active_repo: String::new(),
            issues: Vec::new(),
            selected: None,
            detail_generation: 0,
            release: None,
            sender,
            events,
            next_update: std::time::Instant::now(),
            update_busy: false,
            manual_check: false,
            last_update_error: None,
            notice_until: None,
        };
        app.set_font();
        app.status("Укажите репозиторий в формате владелец/репозиторий.");
        app.layout();
        app.check_updates(false);
        if github::valid_repo(&app.settings.repo) {
            app.refresh();
        }
        Ok(app)
    }

    fn control(&self, id: usize) -> HWND {
        child(self.hwnd, id)
    }

    fn status(&self, value: &str) {
        set_text(self.control(STATUS), value);
    }

    fn notice(&mut self, message: &'static str) {
        set_text(self.control(NOTICE), message);
        self.notice_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(8));
        self.layout();
    }

    fn clear_notice(&mut self) {
        if self.notice_until.take().is_some() {
            set_text(self.control(NOTICE), "");
            self.layout();
        }
    }

    fn dpi(&self) -> i32 {
        unsafe { GetDpiForWindow(self.hwnd).max(96) as i32 }
    }

    fn set_font(&mut self) {
        let size = 15 * self.dpi() * self.settings.zoom.clamp(75, 150) / 9600;
        let font = unsafe {
            CreateFontW(
                -size,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Segoe UI").as_ptr(),
            )
        };
        if !font.is_null() {
            for id in IDS {
                send(self.control(id), WM_SETFONT, font as usize, 1);
            }
            send(
                self.control(LIST),
                LB_SETITEMHEIGHT,
                0,
                (size + 10 * self.dpi() / 96) as LPARAM,
            );
            if !self.font.is_null() {
                unsafe {
                    DeleteObject(self.font);
                }
            }
            self.font = font;
        }
        set_text(
            self.control(ZOOM_IN),
            &format!("+  {}%", self.settings.zoom),
        );
    }

    fn layout(&self) {
        let mut rect: RECT = unsafe { zeroed() };
        unsafe {
            GetClientRect(self.hwnd, &mut rect);
        }
        let dpi = self.dpi();
        let x = |n: i32| n * dpi / 96;
        let row = x(26 * self.settings.zoom.clamp(100, 150) / 100);
        let gap = x(6);
        let width = rect.right - 2 * gap;
        if width <= 0 {
            return;
        }
        let full = width / 2;
        let place = |id, left, top, w: i32, h: i32, visible| unsafe {
            let control = self.control(id);
            MoveWindow(control, left, top, w.max(1), h.max(1), 1);
            ShowWindow(control, if visible { SW_SHOWNA } else { SW_HIDE });
        };
        let notice_visible = self.notice_until.is_some();
        let notice_height = if notice_visible { 2 * row + gap } else { 0 };
        let y = |n| gap + n * (row + gap) + if n >= 4 { notice_height } else { 0 };
        place(REPO, gap, y(0), width - x(96), row, true);
        place(OPEN, gap + width - x(90), y(0), x(90), row, true);
        place(AUTH, gap, y(1), full, row, true);
        place(CLOSED, gap + full, y(1), width - full, row, true);
        place(ZOOM_OUT, gap, y(2), x(30), row, true);
        place(ZOOM_IN, gap + x(33), y(2), x(90), row, true);
        place(AUTO, gap + x(130), y(2), width - x(130), row, true);
        place(UPDATE, gap, y(3), x(180), row, true);
        place(
            NOTICE,
            gap,
            y(4) - notice_height,
            width,
            2 * row,
            notice_visible,
        );
        let detail = self.selected.is_some();
        place(BACK, gap, y(4), x(100), row, detail);
        place(
            BROWSER,
            gap + x(106),
            y(4),
            width - x(106),
            row,
            detail || !self.active_repo.is_empty(),
        );
        let status_height = if notice_visible { row } else { row * 2 };
        let bottom = rect.bottom - status_height - gap;
        place(LIST, gap, y(5), width, bottom - y(5), !detail);
        place(DETAIL, gap, y(5), width, bottom - y(5), detail);
        place(STATUS, gap, bottom + gap, width, status_height, true);
    }

    fn run(&self, job: impl FnOnce() -> Event + Send + 'static) {
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let _ = sender.send(job());
        });
    }

    fn refresh(&mut self) {
        let repo = text(self.control(REPO)).trim().to_owned();
        if !github::valid_repo(&repo) {
            self.status("Укажите репозиторий в формате владелец/репозиторий.");
            return;
        }
        self.settings.repo.clone_from(&repo);
        self.active_repo.clear();
        self.selected = None;
        self.issues.clear();
        send(self.control(LIST), LB_RESETCONTENT, 0, 0);
        self.layout();
        enable(self.control(OPEN), false);
        enable(self.control(CLOSED), false);
        enable(self.control(AUTH), false);
        self.status("Загружаю задачи…");
        let (closed, auth) = (self.settings.closed, self.settings.auth);
        self.run(move || Event::Issues(github::issues(&repo, closed, auth)));
    }

    fn select(&mut self) {
        let index = send(self.control(LIST), LB_GETCURSEL, 0, 0) as usize;
        let Some(issue) = self.issues.get(index) else {
            return;
        };
        let (repo, number, auth) = (issue.repo(), issue.number, self.settings.auth);
        self.selected = Some(index);
        self.detail_generation += 1;
        let generation = self.detail_generation;
        set_text(self.control(DETAIL), "Загружаю комментарии…");
        self.layout();
        self.run(move || Event::Comments(generation, github::comments(&repo, number, auth)));
    }

    fn check_updates(&mut self, manual: bool) {
        if self.update_busy {
            return;
        }
        self.update_busy = true;
        self.manual_check = manual;
        if manual {
            self.clear_notice();
        }
        set_text(self.control(UPDATE), "Проверяю…");
        enable(self.control(UPDATE), false);
        self.run(|| Event::Update(update::available()));
    }

    fn install(&mut self, release: update::Release) {
        self.update_busy = true;
        enable(self.control(UPDATE), false);
        self.status("Скачиваю и проверяю обновление…");
        self.run(move || Event::Install(update::stage(&release)));
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Issues(result) => {
                enable(self.control(OPEN), true);
                enable(self.control(CLOSED), true);
                enable(self.control(AUTH), true);
                match result {
                    Ok(issues) => {
                        self.active_repo.clone_from(&self.settings.repo);
                        self.issues = issues;
                        for issue in &self.issues {
                            let closed = if issue.state == "closed" {
                                "  (закрыта)"
                            } else {
                                ""
                            };
                            let label =
                                wide(&format!("#{}  {}{closed}", issue.number, issue.title));
                            send(
                                self.control(LIST),
                                LB_ADDSTRING,
                                0,
                                label.as_ptr() as LPARAM,
                            );
                        }
                        self.status(&format!("Задач: {}", self.issues.len()));
                        self.layout();
                    }
                    Err(error) => self.status(&error),
                }
            }
            Event::Comments(generation, result) if generation == self.detail_generation => {
                if let Some(issue) = self.selected.and_then(|index| self.issues.get(index)) {
                    let mut detail = format!(
                        "#{}  {}\n\n{}",
                        issue.number,
                        issue.title,
                        issue.body.as_deref().unwrap_or("")
                    );
                    match result {
                        Ok(comments) => {
                            for comment in comments {
                                detail.push_str(&format!(
                                    "\n\n{}\n{}",
                                    comment.user.login, comment.body
                                ));
                            }
                        }
                        Err(error) => detail.push_str(&format!("\n\n{error}")),
                    }
                    set_text(
                        self.control(DETAIL),
                        &detail.replace("\r\n", "\n").replace('\n', "\r\n"),
                    );
                }
            }
            Event::Comments(..) => {}
            Event::Update(result) => {
                self.update_busy = false;
                let delay = if result.is_err() { 45 } else { 15 * 60 };
                self.next_update =
                    std::time::Instant::now() + std::time::Duration::from_secs(delay);
                enable(self.control(UPDATE), true);
                if result.is_ok() {
                    self.last_update_error = None;
                    self.clear_notice();
                }
                match result {
                    Ok(Some(release)) => {
                        set_text(
                            self.control(UPDATE),
                            &format!("Установить {}", release.tag_name),
                        );
                        self.release = Some(release.clone());
                        if self.settings.auto {
                            self.install(release);
                        }
                    }
                    Ok(None) => {
                        set_text(self.control(UPDATE), "Обновлений нет");
                        self.release = None;
                    }
                    Err(error) => {
                        set_text(self.control(UPDATE), "Повторить проверку");
                        self.release = None;
                        let message = update::check_error_message(&error);
                        if self.manual_check || self.last_update_error != Some(message) {
                            self.notice(message);
                        }
                        self.last_update_error = Some(message);
                    }
                }
            }
            Event::Install(result) => match result {
                Ok(()) => {
                    self.save();
                    unsafe {
                        PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                    }
                }
                Err(_) => {
                    self.update_busy = false;
                    self.next_update =
                        std::time::Instant::now() + std::time::Duration::from_secs(45);
                    enable(self.control(UPDATE), true);
                    self.status("");
                    self.notice("Не удалось установить обновление. Повторите попытку.");
                }
            },
        }
    }

    fn command(&mut self, id: usize, code: usize) {
        match id {
            OPEN => self.refresh(),
            AUTH | CLOSED | AUTO => {
                self.settings.auth = checked(self.control(AUTH));
                self.settings.closed = checked(self.control(CLOSED));
                self.settings.auto = checked(self.control(AUTO));
                if id != AUTO && github::valid_repo(&text(self.control(REPO))) {
                    self.refresh();
                }
            }
            ZOOM_OUT | ZOOM_IN => {
                let step = if id == ZOOM_OUT { -5 } else { 5 };
                self.settings.zoom = (self.settings.zoom + step).clamp(75, 150);
                self.set_font();
                self.layout();
            }
            UPDATE => match self.release.clone() {
                Some(release) => self.install(release),
                None => self.check_updates(true),
            },
            LIST if code == LBN_SELCHANGE as usize || code == LBN_DBLCLK as usize => self.select(),
            BACK => {
                self.selected = None;
                self.layout();
            }
            BROWSER => {
                let url = match self.selected.and_then(|index| self.issues.get(index)) {
                    Some(issue) => format!(
                        "https://github.com/{}/issues/{}",
                        issue.repo(),
                        issue.number
                    ),
                    None => format!("https://github.com/{}/issues/new", self.active_repo),
                };
                if let Some(system) = std::env::var_os("SystemRoot") {
                    let _ = Command::new(PathBuf::from(system).join("explorer.exe"))
                        .arg(url)
                        .creation_flags(0x08000000)
                        .spawn();
                }
            }
            _ => {}
        }
    }

    fn save(&mut self) {
        let mut rect: RECT = unsafe { zeroed() };
        if unsafe {
            IsIconic(self.hwnd) == 0
                && IsZoomed(self.hwnd) == 0
                && GetWindowRect(self.hwnd, &mut rect) != 0
        } {
            self.settings.width = (rect.right - rect.left) * 96 / self.dpi();
            self.settings.height = (rect.bottom - rect.top) * 96 / self.dpi();
        }
        self.settings.repo = text(self.control(REPO)).trim().to_owned();
        self.settings.save();
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if matches!(
        msg,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN
    ) {
        let surface = msg != WM_CTLCOLORSTATIC || lp as HWND == child(hwnd, DETAIL);
        unsafe {
            let color = if lp as HWND == child(hwnd, NOTICE) {
                0x8bc4ff
            } else {
                TEXT
            };
            SetTextColor(wp as HDC, color);
            SetBkColor(wp as HDC, if surface { SURFACE } else { BG });
        }
        return brush(if surface { SURFACE } else { BG }) as LRESULT;
    }
    if msg == WM_DRAWITEM {
        let item = unsafe { &*(lp as *const DRAWITEMSTRUCT) };
        let mut rect = item.rcItem;
        let list = item.CtlID == LIST as u32;
        let accent = item.CtlID == OPEN as u32 && item.itemState & ODS_DISABLED == 0;
        let color = if item.itemState & ODS_SELECTED != 0 {
            0x664c39
        } else if accent {
            ACCENT
        } else if list && item.itemID % 2 == 1 {
            0x302318
        } else {
            SURFACE
        };
        unsafe {
            let fill = CreateSolidBrush(color);
            FillRect(item.hDC, &rect, fill);
            DeleteObject(fill);
            let font = send(item.hwndItem, WM_GETFONT, 0, 0);
            let previous = SelectObject(item.hDC, font as _);
            SetTextColor(
                item.hDC,
                if accent {
                    BG
                } else if item.itemState & ODS_DISABLED == 0 {
                    TEXT
                } else {
                    0x9d8e80
                },
            );
            SetBkMode(item.hDC, TRANSPARENT as i32);
            let mut caption = if list && item.itemID != u32::MAX {
                let length = send(item.hwndItem, LB_GETTEXTLEN, item.itemID as usize, 0);
                let mut value = vec![0u16; length.max(0) as usize + 1];
                if length >= 0 {
                    send(
                        item.hwndItem,
                        LB_GETTEXT,
                        item.itemID as usize,
                        value.as_mut_ptr() as LPARAM,
                    );
                }
                rect.left += 9 * GetDpiForWindow(hwnd).max(96) as i32 / 96;
                rect.right -= 7;
                value
            } else if list {
                vec![0]
            } else {
                wide(&text(item.hwndItem))
            };
            DrawTextW(
                item.hDC,
                caption.as_mut_ptr(),
                -1,
                &mut rect,
                (if list { DT_LEFT } else { DT_CENTER })
                    | DT_VCENTER
                    | DT_SINGLELINE
                    | DT_END_ELLIPSIS
                    | DT_NOPREFIX,
            );
            SelectObject(item.hDC, previous);
            if item.itemState & ODS_FOCUS != 0 {
                DrawFocusRect(item.hDC, &rect);
            }
        }
        return 1;
    }
    if msg == WM_DESTROY {
        unsafe {
            PostQuitMessage(0);
        }
        return 0;
    }
    if msg == WM_GETMINMAXINFO {
        let dpi = unsafe { GetDpiForWindow(hwnd).max(96) as i32 };
        let info = unsafe { &mut *(lp as *mut MINMAXINFO) };
        info.ptMinTrackSize.x = 365 * dpi / 96;
        info.ptMinTrackSize.y = 420 * dpi / 96;
        return 0;
    }
    let handled = APP.with(|cell| {
        let Ok(mut borrowed) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(app) = borrowed.as_mut() else {
            return false;
        };
        match msg {
            WM_SIZE => app.layout(),
            WM_DPICHANGED => {
                let rect = unsafe { &*(lp as *const RECT) };
                unsafe {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                app.set_font();
                app.layout();
            }
            WM_TIMER => {
                while let Ok(event) = app.events.try_recv() {
                    app.event(event);
                }
                if app
                    .notice_until
                    .is_some_and(|until| std::time::Instant::now() >= until)
                {
                    app.clear_notice();
                }
                if app.settings.auto
                    && !app.update_busy
                    && std::time::Instant::now() >= app.next_update
                {
                    app.check_updates(false);
                }
            }
            WM_COMMAND => app.command(wp & 0xffff, (wp >> 16) & 0xffff),
            WM_CLOSE => {
                app.save();
                unsafe {
                    DestroyWindow(hwnd);
                }
            }
            _ => return false,
        }
        true
    });
    if handled {
        0
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
}

pub fn show_error(message: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(message).as_ptr(),
            wide("GitHub Issues").as_ptr(),
            MB_ICONERROR,
        );
    }
}

pub fn open() -> io::Result<()> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = GetModuleHandleW(null());
        let class = wide("GitHubIssuesWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: brush(BG),
            hIcon: LoadIconW(instance, 101usize as *const u16),
            ..zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(io::Error::last_os_error());
        }
        let settings = Settings::load();
        let mut work: RECT = zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0);
        let dpi = GetDpiForSystem().max(96) as i32;
        let width = (settings.width.max(365) * dpi / 96).min((work.right - work.left).max(365));
        let height = (settings.height.max(420) * dpi / 96).min((work.bottom - work.top).max(420));
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.as_ptr(),
            wide(concat!("GitHub Issues ", env!("CARGO_PKG_VERSION"))).as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let dark: i32 = 1;
        DwmSetWindowAttribute(hwnd, 20, (&dark as *const i32).cast(), 4);
        send(hwnd, WM_SETICON, ICON_SMALL as usize, wc.hIcon as LPARAM);
        let app = App::create(hwnd, settings)?;
        APP.with(|cell| cell.replace(Some(app)));
        SetTimer(hwnd, 1, 100, None);
        ShowWindow(hwnd, SW_SHOWNORMAL);
        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.message == WM_KEYDOWN && msg.wParam == 13 && msg.hwnd == child(hwnd, REPO) {
                send(hwnd, WM_COMMAND, OPEN, 0);
            } else if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        APP.with(|cell| {
            if let Some(app) = cell.borrow_mut().take() {
                DeleteObject(app.font);
            }
        });
        Ok(())
    }
}
