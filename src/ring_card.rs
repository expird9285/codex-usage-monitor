//! Hover card for the ring widget: a small flyout drawn above the hovered
//! ring with that provider's 5-hour and weekly quota, in place of a system
//! tooltip that follows the cursor and covers the neighbouring rings.
//!
//! The card is a layered popup. It lets clicks through while it only follows
//! the hover; once pinned it takes clicks so its "open app" link works.
//! `window.rs` decides what it shows and animates where it sits; this module
//! draws and places it and reports clicks on the link.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::localization::LanguageId;
use crate::native_interop::{self, Color};
use crate::provider_icons::{self, Provider};

/// One quota window (5-hour or weekly) in the card.
#[derive(Clone)]
pub struct CardRow {
    pub label: String,
    /// Right-aligned headline, such as "62% 남음".
    pub value: String,
    /// Remaining fraction for the bar; `None` draws only the track.
    pub remaining: Option<f64>,
    pub fill: Color,
    /// Reset line under the bar, such as "3시간 후 초기화 · 14:30".
    pub detail: String,
    /// The hovered ring half: its label reads in the primary colour.
    pub emphasized: bool,
}

/// One line of the cumulative-usage section: label left, value right, and an
/// optional muted line beneath.
#[derive(Clone)]
pub struct CardStat {
    pub label: String,
    pub value: String,
    pub detail: Option<String>,
}

#[derive(Clone)]
pub struct CardContent {
    pub provider: Provider,
    pub title: String,
    pub rows: Vec<CardRow>,
    /// Lines right after the quota rows, such as the limit-reset tickets.
    pub extras: Vec<CardStat>,
    /// Heading of the stats section, drawn under a hairline after the rows.
    pub stats_title: Option<String>,
    pub stats: Vec<CardStat>,
    pub warning: Option<String>,
    /// Last line; a clickable link (such as "Claude 열기") when the card is
    /// interactive.
    pub hint: Option<String>,
    pub dark: bool,
    pub language: LanguageId,
    /// Physical pixels per design pixel (monitor DPI / 96).
    pub scale: f64,
}

/// Where the card goes, in screen pixels.
#[derive(Clone, Copy)]
pub struct CardPlacement {
    /// Horizontal centre of the hovered ring.
    pub center_x: i32,
    /// Top and bottom of the widget; the card sits above it, or below when
    /// there is no room (a taskbar at the top of the screen).
    pub anchor_top: i32,
    pub anchor_bottom: i32,
    /// 0..≈1 spring progress: fades in and rises into place.
    pub progress: f64,
    /// Pinned: the card takes clicks and its hint works as a link.
    pub interactive: bool,
}

static CARD_HWND: AtomicIsize = AtomicIsize::new(0);
/// Last frame, so the card can redraw itself when the link's hover changes.
static LAST: Mutex<Option<(CardContent, CardPlacement)>> = Mutex::new(None);
/// The link's rectangle in screen pixels while the card is interactive.
static LINK: Mutex<Option<RECT>> = Mutex::new(None);
static LINK_HOT: AtomicBool = AtomicBool::new(false);
static ON_LINK: Mutex<Option<fn()>> = Mutex::new(None);

/// Called (on the UI thread) when the pinned card's link is clicked.
pub fn set_link_handler(handler: fn()) {
    *ON_LINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(handler);
}

/// Whether a screen point lies on the visible card.
pub fn contains_point(point: POINT) -> bool {
    let existing = CARD_HWND.load(Ordering::Relaxed);
    if existing == 0 {
        return false;
    }
    let hwnd = HWND(existing as *mut _);
    unsafe {
        let mut rect = RECT::default();
        IsWindowVisible(hwnd).as_bool()
            && GetWindowRect(hwnd, &mut rect).is_ok()
            && point.x >= rect.left
            && point.x < rect.right
            && point.y >= rect.top
            && point.y < rect.bottom
    }
}

struct Palette {
    background: Color,
    border: Color,
    primary: Color,
    secondary: Color,
    muted: Color,
    track: Color,
    warning: Color,
}

fn palette(dark: bool) -> Palette {
    let c = Color::from_hex;
    if dark {
        Palette {
            background: c("#2B2B2B"),
            border: c("#3F3F3F"),
            primary: c("#FFFFFF"),
            secondary: c("#B4B4B4"),
            muted: c("#8C8C8C"),
            track: c("#454545"),
            warning: c("#FCCF6B"),
        }
    } else {
        Palette {
            background: c("#FBFBFB"),
            border: c("#E2E2E2"),
            primary: c("#1B1B1B"),
            secondary: c("#5D5D5D"),
            muted: c("#7A7A7A"),
            track: c("#E4E4E4"),
            warning: c("#9D5D00"),
        }
    }
}

// Layout in design pixels (scaled by `CardContent::scale`).
const WIDTH: f64 = 236.0;
const SHADOW: f64 = 12.0;
const PAD: f64 = 14.0;
const RADIUS: f64 = 8.0;
const HEADER_H: f64 = 20.0;
const LOGO: f64 = 16.0;
const AFTER_HEADER: f64 = 12.0;
const LABEL_H: f64 = 17.0;
const BAR_GAP: f64 = 6.0;
const BAR_H: f64 = 6.0;
const DETAIL_H: f64 = 16.0;
const ROW_GAP: f64 = 12.0;
const NOTE_GAP: f64 = 10.0;
const NOTE_H: f64 = 16.0;
const ANCHOR_GAP: f64 = 6.0;
const RISE: f64 = 6.0;
/// Space above and below the hairline that opens the stats section.
const SECTION_GAP: f64 = 12.0;
const SECTION_TITLE_H: f64 = 16.0;
const STAT_GAP: f64 = 6.0;

fn stats_height(content: &CardContent) -> f64 {
    if content.stats.is_empty() && content.stats_title.is_none() {
        return 0.0;
    }
    let lines: f64 = content
        .stats
        .iter()
        .map(|stat| LABEL_H + if stat.detail.is_some() { DETAIL_H } else { 0.0 })
        .sum();
    let gaps = content.stats.len().saturating_sub(1) as f64 * STAT_GAP;
    let title = if content.stats_title.is_some() {
        SECTION_TITLE_H
            + if content.stats.is_empty() {
                0.0
            } else {
                STAT_GAP
            }
    } else {
        0.0
    };
    SECTION_GAP * 2.0 + title + lines + gaps
}

fn extras_height(content: &CardContent) -> f64 {
    content
        .extras
        .iter()
        .enumerate()
        .map(|(index, extra)| {
            let gap = if index == 0 && content.rows.is_empty() {
                AFTER_HEADER
            } else {
                ROW_GAP
            };
            gap + LABEL_H
                + if extra.detail.is_some() {
                    DETAIL_H
                } else {
                    0.0
                }
        })
        .sum()
}

fn card_height(content: &CardContent) -> f64 {
    let rows = content.rows.len() as f64;
    let notes = content.warning.is_some() as u8 as f64 + content.hint.is_some() as u8 as f64;
    PAD * 2.0
        + HEADER_H
        + if rows > 0.0 {
            AFTER_HEADER
                + rows * (LABEL_H + BAR_GAP + BAR_H + BAR_GAP + DETAIL_H)
                + (rows - 1.0) * ROW_GAP
        } else {
            0.0
        }
        + extras_height(content)
        + stats_height(content)
        + notes * (NOTE_GAP + NOTE_H)
}

pub fn preview_height(content: &CardContent) -> i32 {
    (card_height(content) * content.scale).round() as i32
        + 2 * (SHADOW * content.scale).round() as i32
}

pub fn paint_preview(dc: HDC, content: &CardContent, area: RECT) {
    let style = if content.hint.is_some() {
        LinkStyle::Link
    } else {
        LinkStyle::Plain
    };
    render(dc, content, style, |source, width, height| unsafe {
        let left = area.left + (area.right - area.left - width) / 2;
        let _ = AlphaBlend(
            dc,
            left,
            area.top,
            width,
            height,
            source,
            0,
            0,
            width,
            height,
            BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: 1,
            },
        );
    });
}

fn cursor_on_link() -> bool {
    let Some(link) = *LINK.lock().unwrap_or_else(|e| e.into_inner()) else {
        return false;
    };
    let mut point = POINT::default();
    let found = unsafe { GetCursorPos(&mut point).is_ok() };
    found
        && point.x >= link.left
        && point.x < link.right
        && point.y >= link.top
        && point.y < link.bottom
}

const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

/// Redraw the last frame when the link's hover state changes.
fn set_link_hot(hot: bool) {
    if LINK_HOT.swap(hot, Ordering::Relaxed) == hot {
        return;
    }
    let last = LAST.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some((content, placement)) = last {
        show(&content, &placement);
    }
}

unsafe extern "system" fn card_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Clicking the card must not take focus from the user's window.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR if cursor_on_link() => {
            if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                SetCursor(hand);
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            use windows::Win32::UI::Input::KeyboardAndMouse::{
                TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
            };
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut track);
            set_link_hot(cursor_on_link());
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            set_link_hot(false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if cursor_on_link() {
                let handler = *ON_LINK.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(handler) = handler {
                    handler();
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn card_hwnd() -> Option<HWND> {
    let existing = CARD_HWND.load(Ordering::Relaxed);
    if existing != 0 {
        return Some(HWND(existing as *mut _));
    }
    unsafe {
        let hinstance = GetModuleHandleW(PCWSTR::null()).ok()?;
        let class = w!("CodexUsageRingCard");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(card_proc),
            hInstance: HINSTANCE(hinstance.0),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // Click-through, never activated, above the taskbar.
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            HWND::default(),
            HMENU::default(),
            hinstance,
            None,
        )
        .ok()?;
        CARD_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        Some(hwnd)
    }
}

pub fn hide() {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *LINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
    LINK_HOT.store(false, Ordering::Relaxed);
    let existing = CARD_HWND.load(Ordering::Relaxed);
    if existing != 0 {
        unsafe {
            let _ = ShowWindow(HWND(existing as *mut _), SW_HIDE);
        }
    }
}

/// Draw the card and move it into place for this animation frame.
pub fn show(content: &CardContent, placement: &CardPlacement) {
    let Some(hwnd) = card_hwnd() else { return };
    let s = content.scale;
    let px = |v: f64| (v * s).round() as i32;
    let shadow = px(SHADOW);
    let card_w = px(WIDTH);
    let card_h = px(card_height(content));
    let progress = placement.progress;

    // Above the widget when it fits on the monitor, otherwise below it.
    let monitor = monitor_rect(POINT {
        x: placement.center_x,
        y: placement.anchor_top,
    });
    let gap = px(ANCHOR_GAP);
    let rise = ((1.0 - progress) * RISE * s).round() as i32;
    let above_top = placement.anchor_top - gap - card_h;
    let card_top = if above_top >= monitor.top {
        above_top + rise
    } else {
        placement.anchor_bottom + gap - rise
    };
    let card_left = (placement.center_x - card_w / 2).clamp(
        monitor.left + gap,
        (monitor.right - gap - card_w).max(monitor.left + gap),
    );

    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((content.clone(), *placement));
    unsafe {
        // Click-through while it only follows the hover.
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let transparent = WS_EX_TRANSPARENT.0 as isize;
        let wanted = if placement.interactive {
            style & !transparent
        } else {
            style | transparent
        };
        if wanted != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
    }
    if !placement.interactive {
        LINK_HOT.store(false, Ordering::Relaxed);
    }
    let link_style = if !placement.interactive {
        LinkStyle::Plain
    } else if LINK_HOT.load(Ordering::Relaxed) {
        LinkStyle::Hot
    } else {
        LinkStyle::Link
    };

    let screen_dc = unsafe { GetDC(HWND::default()) };
    let origin = POINT {
        x: card_left - shadow,
        y: card_top - shadow,
    };
    let link = render(
        screen_dc,
        content,
        link_style,
        |mem_dc, width, height| unsafe {
            let pt_src = POINT { x: 0, y: 0 };
            let pt_dst = POINT {
                x: card_left - shadow,
                y: card_top - shadow,
            };
            let size = SIZE {
                cx: width,
                cy: height,
            };
            let blend = BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: (progress.clamp(0.0, 1.0) * 255.0).round() as u8,
                AlphaFormat: 1,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                Some(&pt_dst),
                Some(&size),
                mem_dc,
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        },
    );
    unsafe {
        ReleaseDC(HWND::default(), screen_dc);
    }
    *LINK.lock().unwrap_or_else(|e| e.into_inner()) =
        link.filter(|_| placement.interactive).map(|r| RECT {
            left: r.left + origin.x,
            top: r.top + origin.y,
            right: r.right + origin.x,
            bottom: r.bottom + origin.y,
        });
}

/// How the hint line is drawn.
#[derive(Clone, Copy, PartialEq)]
enum LinkStyle {
    /// Muted note (the card only follows the hover).
    Plain,
    /// Clickable link.
    Link,
    /// Link under the cursor.
    Hot,
}

/// Paint the whole card (shadow margin included) into a premultiplied 32-bit
/// DIB and hand its DC to `present` along with the bitmap size.
/// Returns the hint's rectangle in bitmap pixels.
fn render(
    screen_dc: HDC,
    content: &CardContent,
    link_style: LinkStyle,
    present: impl FnOnce(HDC, i32, i32),
) -> Option<RECT> {
    let s = content.scale;
    let px = |v: f64| (v * s).round() as i32;
    let shadow = px(SHADOW);
    let card_w = px(WIDTH);
    let card_h = px(card_height(content));
    let width = card_w + 2 * shadow;
    let height = card_h + 2 * shadow;
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let mem_dc = CreateCompatibleDC(screen_dc);
        let dib =
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
        if dib.is_invalid() || bits.is_null() {
            let _ = DeleteDC(mem_dc);
            return None;
        }
        let old_bmp = SelectObject(mem_dc, dib);
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);

        let pal = palette(content.dark);
        let card = Rect {
            x0: shadow as f64,
            y0: shadow as f64,
            x1: (shadow + card_w) as f64,
            y1: (shadow + card_h) as f64,
        };
        // Opaque background first so ClearType text has real colour under it.
        pixels.fill(bgra(pal.background));
        let (bar_tops, link) = paint_text(mem_dc, content, &pal, card, s, link_style);
        let _ = GdiFlush();
        paint_bars(pixels, width, content, &pal, card, s, &bar_tops);
        apply_shape(pixels, width, height, &pal, card, s);

        present(mem_dc, width, height);

        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(dib);
        let _ = DeleteDC(mem_dc);
        link
    }
}

fn monitor_rect(point: POINT) -> RECT {
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            info.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Rect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

fn bgra(c: Color) -> u32 {
    0xFF00_0000 | (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)
}

fn font_face(language: LanguageId) -> &'static str {
    match language {
        LanguageId::Korean => "Malgun Gothic",
        LanguageId::Japanese => "Yu Gothic UI",
        LanguageId::SimplifiedChinese => "Microsoft YaHei UI",
        LanguageId::TraditionalChinese => "Microsoft JhengHei UI",
        _ => "Segoe UI",
    }
}

unsafe fn create_font(language: LanguageId, px: i32, bold: bool) -> HFONT {
    let face = native_interop::wide_str(font_face(language));
    CreateFontW(
        -px,
        0,
        0,
        0,
        if bold {
            FW_SEMIBOLD.0 as i32
        } else {
            FW_NORMAL.0 as i32
        },
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_TT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
        PCWSTR::from_raw(face.as_ptr()),
    )
}

unsafe fn draw_text(hdc: HDC, text: &str, rect: RECT, color: Color, format: DRAW_TEXT_FORMAT) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut rect = rect;
    SetTextColor(hdc, COLORREF(color.to_colorref()));
    DrawTextW(
        hdc,
        &mut wide,
        &mut rect,
        format | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
}

/// Logo, title and every line of text, drawn with GDI onto the opaque card.
/// Returns the top of each row's bar so the bars line up with the text.
unsafe fn paint_text(
    hdc: HDC,
    content: &CardContent,
    pal: &Palette,
    card: Rect,
    s: f64,
    link_style: LinkStyle,
) -> (Vec<i32>, Option<RECT>) {
    let mut bar_tops = Vec::with_capacity(content.rows.len());
    let mut link = None;
    let px = |v: f64| (v * s).round() as i32;
    let left = card.x0 as i32 + px(PAD);
    let right = card.x1 as i32 - px(PAD);
    let mut y = card.y0 as i32 + px(PAD);
    let _ = SetBkMode(hdc, TRANSPARENT);

    let title_font = create_font(content.language, px(13.0), true);
    let label_font = create_font(content.language, px(12.0), false);
    let value_font = create_font(content.language, px(12.5), true);
    let detail_font = create_font(content.language, px(11.5), false);
    let previous = SelectObject(hdc, title_font);

    let logo = px(LOGO);
    provider_icons::draw(
        hdc,
        left,
        y + (px(HEADER_H) - logo) / 2,
        logo,
        content.provider,
    );
    let header = RECT {
        left: left + logo + px(8.0),
        top: y,
        right,
        bottom: y + px(HEADER_H),
    };
    draw_text(hdc, &content.title, header, pal.primary, DT_LEFT);
    y += px(HEADER_H);

    if !content.rows.is_empty() {
        y += px(AFTER_HEADER);
    }
    for (index, row) in content.rows.iter().enumerate() {
        if index > 0 {
            y += px(ROW_GAP);
        }
        let line = |top: i32, h: f64| RECT {
            left,
            top,
            right,
            bottom: top + px(h),
        };
        SelectObject(hdc, label_font);
        let label_color = if row.emphasized {
            pal.primary
        } else {
            pal.secondary
        };
        draw_text(hdc, &row.label, line(y, LABEL_H), label_color, DT_LEFT);
        SelectObject(hdc, value_font);
        draw_text(hdc, &row.value, line(y, LABEL_H), pal.primary, DT_RIGHT);
        bar_tops.push(y + px(LABEL_H + BAR_GAP));
        y += px(LABEL_H + BAR_GAP + BAR_H + BAR_GAP);
        SelectObject(hdc, detail_font);
        draw_text(hdc, &row.detail, line(y, DETAIL_H), pal.muted, DT_LEFT);
        y += px(DETAIL_H);
    }

    for (index, extra) in content.extras.iter().enumerate() {
        y += px(if index == 0 && content.rows.is_empty() {
            AFTER_HEADER
        } else {
            ROW_GAP
        });
        let line = |top: i32, h: f64| RECT {
            left,
            top,
            right,
            bottom: top + px(h),
        };
        SelectObject(hdc, label_font);
        draw_text(hdc, &extra.label, line(y, LABEL_H), pal.secondary, DT_LEFT);
        SelectObject(hdc, value_font);
        draw_text(hdc, &extra.value, line(y, LABEL_H), pal.primary, DT_RIGHT);
        y += px(LABEL_H);
        if let Some(detail) = &extra.detail {
            SelectObject(hdc, detail_font);
            draw_text(hdc, detail, line(y, DETAIL_H), pal.muted, DT_LEFT);
            y += px(DETAIL_H);
        }
    }

    if !content.stats.is_empty() || content.stats_title.is_some() {
        y += px(SECTION_GAP);
        let rule = RECT {
            left,
            top: y,
            right,
            bottom: y + px(1.0).max(1),
        };
        let brush = CreateSolidBrush(COLORREF(pal.border.to_colorref()));
        FillRect(hdc, &rule, brush);
        let _ = DeleteObject(brush);
        y += px(SECTION_GAP);
        let line = |top: i32, h: f64| RECT {
            left,
            top,
            right,
            bottom: top + px(h),
        };
        if let Some(title) = &content.stats_title {
            SelectObject(hdc, detail_font);
            draw_text(hdc, title, line(y, SECTION_TITLE_H), pal.muted, DT_LEFT);
            y += px(SECTION_TITLE_H);
            if !content.stats.is_empty() {
                y += px(STAT_GAP);
            }
        }
        for (index, stat) in content.stats.iter().enumerate() {
            if index > 0 {
                y += px(STAT_GAP);
            }
            SelectObject(hdc, label_font);
            draw_text(hdc, &stat.label, line(y, LABEL_H), pal.secondary, DT_LEFT);
            SelectObject(hdc, value_font);
            draw_text(hdc, &stat.value, line(y, LABEL_H), pal.primary, DT_RIGHT);
            y += px(LABEL_H);
            if let Some(detail) = &stat.detail {
                SelectObject(hdc, detail_font);
                draw_text(hdc, detail, line(y, DETAIL_H), pal.muted, DT_LEFT);
                y += px(DETAIL_H);
            }
        }
    }

    SelectObject(hdc, detail_font);
    if let Some(warning) = &content.warning {
        y += px(NOTE_GAP);
        let rect = RECT {
            left,
            top: y,
            right,
            bottom: y + px(NOTE_H),
        };
        draw_text(hdc, warning, rect, pal.warning, DT_LEFT);
        y += px(NOTE_H);
    }
    if let Some(hint) = &content.hint {
        y += px(NOTE_GAP);
        let text = if link_style == LinkStyle::Plain {
            hint.clone()
        } else {
            format!("{hint} ›")
        };
        // Measure so only the words themselves are clickable.
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut measured = RECT {
            left,
            top: y,
            right,
            bottom: y + px(NOTE_H),
        };
        DrawTextW(
            hdc,
            &mut wide,
            &mut measured,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        let rect = RECT {
            left,
            top: y,
            right: measured.right.min(right),
            bottom: y + px(NOTE_H),
        };
        let color = match link_style {
            LinkStyle::Plain => pal.secondary,
            LinkStyle::Link | LinkStyle::Hot => pal.primary,
        };
        draw_text(hdc, &text, RECT { right, ..rect }, color, DT_LEFT);
        if link_style == LinkStyle::Hot {
            let text_h = measured.bottom - measured.top;
            let base = y + (px(NOTE_H) + text_h) / 2 - px(1.0).max(1);
            let underline = RECT {
                left,
                top: base,
                right: rect.right,
                bottom: base + px(1.0).max(1),
            };
            let brush = CreateSolidBrush(COLORREF(color.to_colorref()));
            FillRect(hdc, &underline, brush);
            let _ = DeleteObject(brush);
        }
        // A slightly taller target than the text line.
        link = Some(RECT {
            left: rect.left - px(4.0),
            top: rect.top - px(4.0),
            right: rect.right + px(4.0),
            bottom: rect.bottom + px(4.0),
        });
        y += px(NOTE_H);
    }

    SelectObject(hdc, previous);
    for font in [title_font, label_font, value_font, detail_font] {
        let _ = DeleteObject(font);
    }
    let _ = y;
    (bar_tops, link)
}

/// Signed distance from (x, y) to a rounded rectangle (negative inside).
fn rounded_distance(x: f64, y: f64, r: Rect, radius: f64) -> f64 {
    let cx = (r.x0 + r.x1) / 2.0;
    let cy = (r.y0 + r.y1) / 2.0;
    let hx = (r.x1 - r.x0) / 2.0 - radius;
    let hy = (r.y1 - r.y0) / 2.0 - radius;
    let qx = (x - cx).abs() - hx;
    let qy = (y - cy).abs() - hy;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - radius
}

fn mix(under: u32, over: Color, amount: f64) -> u32 {
    let a = amount.clamp(0.0, 1.0);
    let channel = |shift: u32, value: u8| {
        let old = f64::from((under >> shift) & 0xFF);
        ((old + (f64::from(value) - old) * a).round() as u32) << shift
    };
    0xFF00_0000 | channel(16, over.r) | channel(8, over.g) | channel(0, over.b)
}

/// Anti-aliased pill bars, drawn straight into the pixels after the text.
fn paint_bars(
    pixels: &mut [u32],
    width: i32,
    content: &CardContent,
    pal: &Palette,
    card: Rect,
    s: f64,
    bar_tops: &[i32],
) {
    let left = card.x0 + (PAD * s).round();
    let right = card.x1 - (PAD * s).round();
    let bar_h = (BAR_H * s).round().max(2.0);
    for (row, top) in content.rows.iter().zip(bar_tops) {
        let track = Rect {
            x0: left,
            y0: f64::from(*top),
            x1: right,
            y1: f64::from(*top) + bar_h,
        };
        let fill_w = row
            .remaining
            .map(|r| r.clamp(0.0, 1.0) * (right - left))
            .filter(|w| *w > 0.0)
            .map(|w| w.max(bar_h));
        let fill = fill_w.map(|w| Rect {
            x1: left + w,
            ..track
        });
        let radius = bar_h / 2.0;
        for y in track.y0.floor() as i32 - 1..=track.y1.ceil() as i32 + 1 {
            for x in track.x0.floor() as i32 - 1..=track.x1.ceil() as i32 + 1 {
                if x < 0 || y < 0 || x >= width {
                    continue;
                }
                let index = (y * width + x) as usize;
                let Some(pixel) = pixels.get(index).copied() else {
                    continue;
                };
                let (fx, fy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                let mut out = pixel;
                let cover = (0.5 - rounded_distance(fx, fy, track, radius)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    out = mix(out, pal.track, cover);
                }
                if let Some(fill) = fill {
                    let cover = (0.5 - rounded_distance(fx, fy, fill, radius)).clamp(0.0, 1.0);
                    if cover > 0.0 {
                        out = mix(out, row.fill, cover);
                    }
                }
                pixels[index] = out;
            }
        }
    }
}

/// Cut the card to a rounded rectangle with a hairline border and a soft
/// shadow, and premultiply alpha for `UpdateLayeredWindow`.
fn apply_shape(pixels: &mut [u32], width: i32, height: i32, pal: &Palette, card: Rect, s: f64) {
    let radius = RADIUS * s;
    let border = s.max(1.0);
    let shadow_reach = SHADOW * s;
    let shadow_card = Rect {
        y0: card.y0 + 2.0 * s,
        y1: card.y1 + 2.0 * s,
        ..card
    };
    for y in 0..height {
        for x in 0..width {
            let index = (y * width + x) as usize;
            let (fx, fy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let d = rounded_distance(fx, fy, card, radius);
            let cover = (0.5 - d).clamp(0.0, 1.0);
            // Pixels within `border` of the edge take the border colour.
            let inner = (0.5 - (d + border)).clamp(0.0, 1.0);
            let color = mix(pixels[index], pal.border, 1.0 - inner);
            let sd = rounded_distance(fx, fy, shadow_card, radius).max(0.0);
            let falloff = (1.0 - sd / shadow_reach).clamp(0.0, 1.0);
            let shadow = 0.16 * falloff * falloff;
            let alpha = cover + (1.0 - cover) * shadow;
            if alpha <= 0.0 {
                pixels[index] = 0;
                continue;
            }
            // Premultiplied: card colour at `cover`, black shadow adds no colour.
            let channel = |shift: u32| {
                ((f64::from((color >> shift) & 0xFF) * cover).round() as u32).min(255) << shift
            };
            let a = ((alpha * 255.0).round() as u32).min(255);
            pixels[index] = (a << 24) | channel(16) | channel(8) | channel(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_distance_is_negative_inside_and_positive_outside() {
        let r = Rect {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 50.0,
        };
        assert!(rounded_distance(50.0, 25.0, r, 8.0) < 0.0);
        assert!(rounded_distance(120.0, 25.0, r, 8.0) > 0.0);
        // The very corner lies outside the rounded edge.
        assert!(rounded_distance(0.5, 0.5, r, 8.0) > 0.0);
    }

    #[test]
    fn card_grows_with_rows_notes_and_stats() {
        let content = |rows: usize, warning: bool| CardContent {
            provider: Provider::Codex,
            title: "Codex".into(),
            rows: (0..rows)
                .map(|_| CardRow {
                    label: String::new(),
                    value: String::new(),
                    remaining: None,
                    fill: Color::from_hex("#000000"),
                    detail: String::new(),
                    emphasized: false,
                })
                .collect(),
            extras: Vec::new(),
            stats_title: None,
            stats: Vec::new(),
            warning: warning.then(String::new),
            hint: None,
            dark: true,
            language: LanguageId::English,
            scale: 1.0,
        };
        assert!(card_height(&content(2, false)) > card_height(&content(1, false)));
        assert!(card_height(&content(2, true)) > card_height(&content(2, false)));
        let mut with_stats = content(2, false);
        with_stats.stats.push(CardStat {
            label: String::new(),
            value: String::new(),
            detail: Some(String::new()),
        });
        assert!(card_height(&with_stats) > card_height(&content(2, false)));
        let mut with_extra = content(2, false);
        with_extra.extras.push(CardStat {
            label: String::new(),
            value: String::new(),
            detail: None,
        });
        assert!(card_height(&with_extra) > card_height(&content(2, false)));
    }

    #[test]
    #[ignore = "set RING_CARD_PREVIEW_DIR to render card previews"]
    fn render_card_previews() {
        let directory = std::path::PathBuf::from(
            std::env::var("RING_CARD_PREVIEW_DIR").expect("output directory"),
        );
        for (dark, language) in [(true, LanguageId::Korean), (false, LanguageId::English)] {
            let content = CardContent {
                provider: Provider::Claude,
                title: "Claude Code".into(),
                rows: vec![
                    CardRow {
                        label: if dark {
                            "5시간 한도"
                        } else {
                            "5-hour limit"
                        }
                        .into(),
                        value: if dark { "62% 남음" } else { "62% left" }.into(),
                        remaining: Some(0.62),
                        fill: Color::from_hex("#D97757"),
                        detail: if dark {
                            "2시간 14분 후 초기화 · 16:30"
                        } else {
                            "Resets in 2h 14m · 16:30"
                        }
                        .into(),
                        emphasized: true,
                    },
                    CardRow {
                        label: if dark {
                            "주간 한도"
                        } else {
                            "Weekly limit"
                        }
                        .into(),
                        value: if dark { "18% 남음" } else { "18% left" }.into(),
                        remaining: Some(0.18),
                        fill: Color::from_hex("#D97757"),
                        detail: if dark {
                            "3일 후 초기화 · 12/05 09:00"
                        } else {
                            "Resets in 3d · 12/05 09:00"
                        }
                        .into(),
                        emphasized: false,
                    },
                ],
                extras: vec![CardStat {
                    label: if dark { "리셋권" } else { "Limit resets" }.into(),
                    value: if dark { "1회 남음" } else { "1 left" }.into(),
                    detail: Some(
                        if dark {
                            "12/11 07:00까지 · 지금 사용 가능"
                        } else {
                            "Use by 12/11 07:00 · usable now"
                        }
                        .into(),
                    ),
                }],
                stats_title: Some(
                    if dark {
                        "누적 사용량 · 8/30부터"
                    } else {
                        "All-time usage · since 8/30"
                    }
                    .into(),
                ),
                stats: vec![
                    CardStat {
                        label: if dark {
                            "일반 토큰"
                        } else {
                            "Regular tokens"
                        }
                        .into(),
                        value: "3.2M".into(),
                        detail: Some(
                            if dark {
                                "입력 8.5K · 출력 3.2M"
                            } else {
                                "Input 8.5K · Output 3.2M"
                            }
                            .into(),
                        ),
                    },
                    CardStat {
                        label: if dark {
                            "캐시 토큰"
                        } else {
                            "Cache tokens"
                        }
                        .into(),
                        value: "835M".into(),
                        detail: Some(
                            if dark {
                                "읽기 821M · 쓰기 14.7M"
                            } else {
                                "Read 821M · Write 14.7M"
                            }
                            .into(),
                        ),
                    },
                    CardStat {
                        label: if dark {
                            "API 환산 비용"
                        } else {
                            "API-price cost"
                        }
                        .into(),
                        value: "≈ $331".into(),
                        detail: None,
                    },
                ],
                warning: None,
                hint: Some(if dark { "Claude 열기" } else { "Open Claude" }.to_string()),
                dark,
                language,
                scale: 1.5,
            };
            let backdrop: u32 = if dark { 0x1F1F1F } else { 0xEEEEEE };
            unsafe {
                let screen = GetDC(HWND::default());
                let style = if dark {
                    LinkStyle::Hot
                } else {
                    LinkStyle::Link
                };
                render(screen, &content, style, |dc, width, height| {
                    let bits = {
                        let bmp = GetCurrentObject(dc, OBJ_BITMAP);
                        let mut info = DIBSECTION::default();
                        GetObjectW(
                            bmp,
                            std::mem::size_of::<DIBSECTION>() as i32,
                            Some((&mut info as *mut DIBSECTION).cast()),
                        );
                        std::slice::from_raw_parts(
                            info.dsBm.bmBits.cast::<u32>(),
                            (width * height) as usize,
                        )
                    };
                    let mut bmp = Vec::new();
                    bmp.extend_from_slice(b"BM");
                    bmp.extend_from_slice(&(54u32 + bits.len() as u32 * 4).to_le_bytes());
                    bmp.extend_from_slice(&[0u8; 4]);
                    bmp.extend_from_slice(&54u32.to_le_bytes());
                    bmp.extend_from_slice(&40u32.to_le_bytes());
                    bmp.extend_from_slice(&width.to_le_bytes());
                    bmp.extend_from_slice(&(-height).to_le_bytes());
                    bmp.extend_from_slice(&1u16.to_le_bytes());
                    bmp.extend_from_slice(&32u16.to_le_bytes());
                    bmp.extend_from_slice(&[0u8; 24]);
                    for &pixel in bits {
                        // Premultiplied source over the backdrop.
                        let a = pixel >> 24;
                        let ch = |shift: u32| {
                            let src = (pixel >> shift) & 0xFF;
                            let dst = (backdrop >> shift) & 0xFF;
                            (src + dst * (255 - a) / 255).min(255) << shift
                        };
                        bmp.extend_from_slice(
                            &(0xFF00_0000 | ch(16) | ch(8) | ch(0)).to_le_bytes(),
                        );
                    }
                    let name = if dark {
                        "card-dark.bmp"
                    } else {
                        "card-light.bmp"
                    };
                    std::fs::write(directory.join(name), bmp).unwrap();
                });
                ReleaseDC(HWND::default(), screen);
            }
        }
    }
}
