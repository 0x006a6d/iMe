//! iMe - キャレット付近にIME状態を表示する軽量ツール
#![windows_subsystem = "windows"]

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Input::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_IME_CONTROL: u32 = 0x0283;
const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IMC_GETOPENSTATUS: usize = 0x0005;
/// IME状態の問い合わせを待つ上限。応答しないウィンドウで監視が止まらないようにする。
const IME_QUERY_TIMEOUT_MS: u32 = 200;

/// 余白の外側に足す幅(px)。Python版(tkinterのLabel)の枠の分で、箱の大きさを揃える。
const BORDER: i32 = 2;

const WM_APP_SHOW: u32 = WM_APP + 1;
const TIMER_HIDE: usize = 1;
const TIMER_FOLLOW: usize = 2;

const EN: u8 = 0;
const JA: u8 = 1;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    always_show: bool,
    hide_delay_ms: u32,
    pos_follow_ms: u32,
    poll_interval: f64,
    font_size: i32,
    pad_x: i32,
    pad_y: i32,
    offset_x: i32,
    offset_y: i32,
    color_ja: String,
    color_en: String,
    opacity: f64,
    show_on_app_switch: bool,
    show_on_focus: bool,
    show_on_ctrl: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            always_show: false,
            hide_delay_ms: 800,
            pos_follow_ms: 100,
            poll_interval: 0.05,
            font_size: 14,
            pad_x: 12,
            pad_y: 4,
            offset_x: 4,
            offset_y: 8,
            color_ja: "#2563EB".into(),
            color_en: "#444444".into(),
            opacity: 0.9,
            show_on_app_switch: true,
            show_on_focus: true,
            show_on_ctrl: false,
        }
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();
static COLOR_JA: AtomicIsize = AtomicIsize::new(0);
static COLOR_EN: AtomicIsize = AtomicIsize::new(0);
/// 監視スレッドが最後に読めたIME状態。Ctrl表示で使う。
static LAST_STATUS: AtomicU8 = AtomicU8::new(EN);
/// LAST_STATUS を読んだときのフォアグラウンドのウィンドウ。
static LAST_HWND: AtomicIsize = AtomicIsize::new(0);
/// 今表示している状態。WM_PAINTで使う。
static SHOWN_STATUS: AtomicU8 = AtomicU8::new(EN);
static CTRL_DOWN: AtomicBool = AtomicBool::new(false);
static CTRL_ARMED: AtomicBool = AtomicBool::new(false);

fn cfg() -> &'static Config {
    CONFIG.get().unwrap()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fatal(msg: &str) -> ! {
    unsafe {
        MessageBoxW(null_mut(), wide(msg).as_ptr(), wide("iMe").as_ptr(), MB_OK | MB_ICONERROR);
    }
    std::process::exit(1)
}

/// "#RRGGBB" を COLORREF (0x00BBGGRR) にする
fn parse_color(s: &str) -> Option<u32> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(((v & 0xFF) << 16) | (v & 0xFF00) | (v >> 16))
}

fn load_config() -> Config {
    let path = match std::env::current_exe() {
        Ok(p) => p.with_file_name("iMe.toml"),
        Err(_) => return Config::default(),
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Config::default(),
        Err(e) => fatal(&format!("{} を読めません: {e}", path.display())),
    };
    match toml::from_str::<Config>(&text) {
        Ok(c) if !c.poll_interval.is_finite() || !c.opacity.is_finite() => {
            fatal(&format!("{} の poll_interval と opacity は数で書いてください", path.display()))
        }
        Ok(c) => c,
        Err(e) => fatal(&format!("{} の書き方に誤りがあります:\n{e}", path.display())),
    }
}

/// フォアグラウンドのウィンドウとそのIME状態。応答が時間内に無いとき、
/// 問い合わせている間にフォアグラウンドが替わったときは None。
fn get_ime_status() -> Option<(isize, u8)> {
    let hwnd = unsafe { GetForegroundWindow() };
    let status = query_ime_status(hwnd)?;
    if unsafe { GetForegroundWindow() } != hwnd {
        return None;
    }
    Some((hwnd as isize, status))
}

fn query_ime_status(hwnd: HWND) -> Option<u8> {
    unsafe {
        if hwnd.is_null() {
            return Some(EN);
        }
        let ime_wnd = ImmGetDefaultIMEWnd(hwnd);
        if ime_wnd.is_null() {
            return Some(EN);
        }
        let mut open: usize = 0;
        if SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL,
            IMC_GETOPENSTATUS,
            0,
            SMTO_ABORTIFHUNG,
            IME_QUERY_TIMEOUT_MS,
            &mut open,
        ) == 0
        {
            return None;
        }
        if open == 0 {
            return Some(EN);
        }
        let mut conv: usize = 0;
        if SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL,
            IMC_GETCONVERSIONMODE,
            0,
            SMTO_ABORTIFHUNG,
            IME_QUERY_TIMEOUT_MS,
            &mut conv,
        ) == 0
        {
            return None;
        }
        Some(if conv & 0x1 != 0 { JA } else { EN })
    }
}

/// キャレット位置を画面座標で取得。戻り値: (x, y, has_caret)
fn get_caret_pos() -> (i32, i32, bool) {
    unsafe {
        let hwnd = GetForegroundWindow();
        let tid = GetWindowThreadProcessId(hwnd, null_mut());
        let mut gui: GUITHREADINFO = zeroed();
        gui.cbSize = size_of::<GUITHREADINFO>() as u32;
        if GetGUIThreadInfo(tid, &mut gui) != 0 && !gui.hwndCaret.is_null() {
            let mut pt = POINT { x: gui.rcCaret.left, y: gui.rcCaret.bottom };
            ClientToScreen(gui.hwndCaret, &mut pt);
            return (pt.x, pt.y, true);
        }
        // フォールバック: マウスカーソル位置
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        (pt.x, pt.y, false)
    }
}

/// 点(x, y)を含むモニタの実効DPIを返す。取得できなければ96。
fn get_dpi_at(x: i32, y: i32) -> i32 {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (0u32, 0u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) == 0 && dx > 0 {
            return dx as i32;
        }
        96
    }
}

fn scale(v: i32, dpi: i32, base: i32) -> i32 {
    (v as f64 * dpi as f64 / base as f64).round() as i32
}

/// 「あ」はSegoe UIに字形が無く、代わりに当たる書体は太字にならないので、
/// Segoe UIの代わりとしてWindowsが使うYu Gothic UIを直接指定する。
unsafe fn create_font(dpi: i32, status: u8) -> HFONT {
    let face = if status == JA { "Yu Gothic UI" } else { "Segoe UI" };
    CreateFontW(
        -scale(cfg().font_size, dpi, 72).max(1),
        0,
        0,
        0,
        FW_BOLD as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        0,
        0,
        CLEARTYPE_QUALITY as u32,
        0,
        wide(face).as_ptr(),
    )
}

fn label(status: u8) -> [u16; 1] {
    [if status == JA { 'あ' as u16 } else { 'A' as u16 }]
}

/// 箱の大きさを決めて (x, y) の近くに置く
unsafe fn place(hwnd: HWND, x: i32, y: i32, dpi: i32, status: u8) {
    let c = cfg();
    let hdc = GetDC(hwnd);
    let font = create_font(dpi, status);
    let old = SelectObject(hdc, font);
    let mut sz = SIZE { cx: 0, cy: 0 };
    let text = label(status);
    GetTextExtentPoint32W(hdc, text.as_ptr(), 1, &mut sz);
    SelectObject(hdc, old);
    DeleteObject(font);
    ReleaseDC(hwnd, hdc);
    let w = sz.cx + 2 * (scale(c.pad_x, dpi, 96).max(1) + BORDER);
    let h = sz.cy + 2 * (scale(c.pad_y, dpi, 96).max(1) + BORDER);
    SetWindowPos(
        hwnd,
        HWND_TOPMOST,
        x + scale(c.offset_x, dpi, 96),
        y + scale(c.offset_y, dpi, 96),
        w,
        h,
        SWP_NOACTIVATE | SWP_SHOWWINDOW,
    );
}

unsafe fn show(hwnd: HWND, status: u8) {
    let c = cfg();
    let (x, y, has_caret) = get_caret_pos();
    let dpi = get_dpi_at(x, y);
    SHOWN_STATUS.store(status, Ordering::Relaxed);
    place(hwnd, x, y, dpi, status);
    InvalidateRect(hwnd, null(), 1);
    if c.always_show && has_caret {
        // キャレット取れた: 常時表示で追従
        KillTimer(hwnd, TIMER_HIDE);
        SetTimer(hwnd, TIMER_FOLLOW, c.pos_follow_ms.max(10), None);
    } else {
        // キャレット取れない or 切替時のみモード: 一定時間後に消す
        KillTimer(hwnd, TIMER_FOLLOW);
        SetTimer(hwnd, TIMER_HIDE, c.hide_delay_ms, None);
    }
}

unsafe fn hide(hwnd: HWND) {
    KillTimer(hwnd, TIMER_HIDE);
    KillTimer(hwnd, TIMER_FOLLOW);
    ShowWindow(hwnd, SW_HIDE);
}

/// 常時表示モード: キャレット位置に追従。キャレット取れなくなったら消す
unsafe fn follow_caret(hwnd: HWND) {
    let (x, y, has_caret) = get_caret_pos();
    if has_caret {
        place(hwnd, x, y, get_dpi_at(x, y), SHOWN_STATUS.load(Ordering::Relaxed));
    } else {
        hide(hwnd);
    }
}

unsafe fn paint(hwnd: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc: RECT = zeroed();
    GetClientRect(hwnd, &mut rc);
    let status = SHOWN_STATUS.load(Ordering::Relaxed);
    let color = if status == JA { &COLOR_JA } else { &COLOR_EN }.load(Ordering::Relaxed) as u32;
    let brush = CreateSolidBrush(color);
    FillRect(hdc, &rc, brush);
    DeleteObject(brush);
    let font = create_font(GetDpiForWindow(hwnd) as i32, status);
    let old = SelectObject(hdc, font);
    SetBkMode(hdc, TRANSPARENT as i32);
    SetTextColor(hdc, 0x00FF_FFFF);
    let text = label(status);
    DrawTextW(hdc, text.as_ptr(), 1, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(hdc, old);
    DeleteObject(font);
    EndPaint(hwnd, &ps);
}

/// Ctrlを押している間だけマウスのボタン・ホイールを受け取る
unsafe fn watch_mouse(hwnd: HWND, on: bool) {
    let rid = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 2,
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { hwnd } else { null_mut() },
    };
    RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32);
}

/// Ctrl以外のキーかマウスのボタンが押されているか。
/// IMEの状態を表すキー(0x15〜0x1A、0xE5以降)は、押していなくても押下中と
/// 報告されることがある(日本語IMEでVK_KANJI)ので見ない。
fn other_key_down() -> bool {
    (0x01..=0xE4u16)
        .filter(|vk| !(0x15..=0x1A).contains(vk))
        .filter(|vk| ![VK_CONTROL, VK_LCONTROL, VK_RCONTROL].contains(vk))
        .any(|vk| unsafe { GetAsyncKeyState(vk as i32) < 0 })
}

/// Ctrlキーだけを押して離したときに表示する（他のキーやマウス操作と組み合わせたら出さない）
unsafe fn on_raw_input(hwnd: HWND, lparam: LPARAM) {
    let mut raw: RAWINPUT = zeroed();
    let mut size = size_of::<RAWINPUT>() as u32;
    let got = GetRawInputData(
        lparam as HRAWINPUT,
        RID_INPUT,
        &mut raw as *mut RAWINPUT as *mut _,
        &mut size,
        size_of::<RAWINPUTHEADER>() as u32,
    );
    if got == u32::MAX {
        return;
    }
    if raw.header.dwType == RIM_TYPEMOUSE {
        if raw.data.mouse.Anonymous.Anonymous.usButtonFlags != 0 {
            CTRL_ARMED.store(false, Ordering::Relaxed);
        }
        return;
    }
    if raw.header.dwType != RIM_TYPEKEYBOARD {
        return;
    }
    let kb = raw.data.keyboard;
    if kb.VKey == 0xFF {
        return;
    }
    let is_up = kb.Flags as u32 & RI_KEY_BREAK != 0;
    if kb.VKey != VK_CONTROL {
        if !is_up {
            CTRL_ARMED.store(false, Ordering::Relaxed);
        }
        return;
    }
    if !is_up {
        if !CTRL_DOWN.swap(true, Ordering::Relaxed) {
            CTRL_ARMED.store(!other_key_down(), Ordering::Relaxed);
            watch_mouse(hwnd, true);
        }
    } else {
        CTRL_DOWN.store(false, Ordering::Relaxed);
        watch_mouse(hwnd, false);
        // 最後に読めた状態が今のフォアグラウンドのものであるときだけ出す
        if CTRL_ARMED.swap(false, Ordering::Relaxed)
            && GetForegroundWindow() as isize == LAST_HWND.load(Ordering::Relaxed)
        {
            show(hwnd, LAST_STATUS.load(Ordering::Relaxed));
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_SHOW => {
            // 知らせが届くまでの間にフォアグラウンドが替わっていたら出さない
            if GetForegroundWindow() as isize == lparam {
                show(hwnd, wparam as u8);
            }
            0
        }
        WM_TIMER => {
            match wparam {
                TIMER_HIDE => hide(hwnd),
                TIMER_FOLLOW => follow_caret(hwnd),
                _ => {}
            }
            0
        }
        WM_INPUT => {
            on_raw_input(hwnd, lparam);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_ERASEBKGND => 1,
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// IME状態を監視し、表示すべき変化があれば表示ウィンドウへ知らせる
fn poll(hwnd_ui: isize) {
    let c = cfg();
    let interval = Duration::from_secs_f64(c.poll_interval.clamp(0.005, 10.0));
    let post = |hwnd: isize, status: u8| unsafe {
        PostMessageW(hwnd_ui as HWND, WM_APP_SHOW, status as usize, hwnd);
    };
    let remember = |hwnd: isize, status: u8| {
        LAST_STATUS.store(status, Ordering::Relaxed);
        LAST_HWND.store(hwnd, Ordering::Relaxed);
    };

    // 起動時に1回表示する
    std::thread::sleep(Duration::from_millis(500));
    if let Some((h, s)) = get_ime_status() {
        remember(h, s);
        post(h, s);
    }

    let mut prev_status: Option<u8> = None;
    let mut prev_hwnd: Option<isize> = None;
    let mut prev_has_caret = false;
    loop {
        std::thread::sleep(interval);
        // 時間内に応答が無ければこの回は飛ばし、次の回でまた問い合わせる
        let Some((hwnd, status)) = get_ime_status() else { continue };
        remember(hwnd, status);
        let (_, _, has_caret) = get_caret_pos();
        let app_switched = prev_hwnd.is_some_and(|p| p != hwnd);
        let changed = prev_status.is_some_and(|p| p != status);
        let caret_appeared = has_caret && !prev_has_caret;

        let should_show = (changed && (!app_switched || c.show_on_app_switch))
            || (c.always_show && prev_status.is_none())
            || (c.show_on_focus && caret_appeared);
        if should_show {
            post(hwnd, status);
        }
        prev_status = Some(status);
        prev_hwnd = Some(hwnd);
        prev_has_caret = has_caret;
    }
}

fn main() {
    unsafe {
        // ウィンドウ生成前にDPI対応を宣言する。宣言しないと、GetGUIThreadInfoが返すrcCaret
        // (対象アプリの物理ピクセルのまま)とClientToScreenが仮想化するクライアント原点が
        // 混ざった座標になり、キャレットが右下に行くほどポップアップが離れていく。
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let c = load_config();
        let ja = parse_color(&c.color_ja)
            .unwrap_or_else(|| fatal(&format!("color_ja は \"#RRGGBB\" で書いてください: {}", c.color_ja)));
        let en = parse_color(&c.color_en)
            .unwrap_or_else(|| fatal(&format!("color_en は \"#RRGGBB\" で書いてください: {}", c.color_en)));
        COLOR_JA.store(ja as isize, Ordering::Relaxed);
        COLOR_EN.store(en as isize, Ordering::Relaxed);
        let alpha = (c.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let show_on_ctrl = c.show_on_ctrl;
        let _ = CONFIG.set(c);

        let hinst = GetModuleHandleW(null());
        let class = wide("iMeIndicator");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
        };
        if RegisterClassW(&wc) == 0 {
            fatal("ウィンドウクラスを登録できません");
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            class.as_ptr(),
            wide("iMe").as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            fatal("ウィンドウを作れません");
        }
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);

        if show_on_ctrl {
            let rid = RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 6,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: hwnd,
            };
            if RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) == 0 {
                fatal("キーボードの入力を受け取る登録ができません");
            }
        }

        let hwnd_ui = hwnd as isize;
        std::thread::spawn(move || poll(hwnd_ui));

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
    }
}
