//! Static sample painted by the same renderer as the taskbar widget.
use super::*;

const USED: [[f64; 3]; 2] = [[26.0, 62.0, 82.0], [11.0, 52.0, 83.0]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WidgetSample {
    appearance: Appearance,
    system_dark: bool,
    mode: QuotaDisplayMode,
    providers: [bool; 3],
    visible_rows: [bool; 2],
}

impl WidgetSample {
    pub(super) fn from_state(s: &AppState) -> Self {
        Self {
            appearance: s.appearance,
            system_dark: s.is_dark,
            mode: s.quota_display_mode,
            providers: [s.show_claude_code, s.show_codex, s.show_antigravity],
            visible_rows: [s.show_session_window, s.show_weekly_window],
        }
    }

    pub(super) fn size(self, language: LanguageId) -> (i32, i32) {
        let [claude, codex, antigravity] = self.providers;
        let count = active_model_count(claude, codex, antigravity);
        (
            total_widget_width_for(count, language, self.appearance),
            sc(WIDGET_HEIGHT),
        )
    }

    pub(super) fn paint(
        self,
        dc: HDC,
        pixels: &mut [u32],
        (width, height): (i32, i32),
        language: LanguageId,
    ) {
        let content = sample(self, language);
        paint_content(dc, width, height, &content);
        if self.appearance.bar_style == BarStyle::Ring {
            unsafe {
                let _ = GdiFlush();
            }
            composite_rings(pixels, width, height, &content);
        }
    }
}

fn sample(sample: WidgetSample, language: LanguageId) -> WidgetContent<'static> {
    let WidgetSample {
        appearance,
        system_dark,
        mode,
        providers,
        visible_rows,
    } = sample;
    let strings = language.strings();
    let suffixes = [strings.hour_suffix, strings.day_suffix];
    let today = SYSTEMTIME {
        wYear: 2026,
        wMonth: 11,
        wDay: 22,
        ..Default::default()
    };
    let text = std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            let percent = mode.percentage(USED[row][column]);
            let time = column + 1;
            let reset = if appearance.reset_time_display == ResetTimeDisplay::Clock {
                let reset = SYSTEMTIME {
                    wDay: if row == 0 {
                        today.wDay
                    } else {
                        28 + column as u16
                    },
                    wHour: 20 + column as u16,
                    wMinute: 4,
                    ..today
                };
                short_reset_time(reset, today, row == 1)
            } else {
                format!("{time}{}", suffixes[row])
            };
            format!("{percent:.0}% {reset}").into()
        })
    });
    WidgetContent {
        system_dark,
        appearance,
        language,
        mode,
        providers,
        visible_rows,
        used: USED,
        text,
        ring_split: [0.0; 3],
        icon_grow: [0.0; 3],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PopupSample {
    appearance: Appearance,
    system_dark: bool,
    provider: usize,
    visible_rows: [bool; 2],
    popup: PopupSettings,
}

impl PopupSample {
    pub(super) fn from_state(s: &AppState) -> Self {
        Self {
            appearance: s.appearance,
            system_dark: s.is_dark,
            provider: if s.show_codex {
                1
            } else if s.show_claude_code {
                0
            } else {
                2
            },
            visible_rows: [s.show_session_window, s.show_weekly_window],
            popup: s.popup,
        }
    }

    pub(super) fn provider_name(self) -> &'static str {
        ["Claude Code", "Codex", "Antigravity"][self.provider]
    }

    pub(super) fn card(self, language: LanguageId, scale: f64) -> crate::ring_card::CardContent {
        use crate::ring_card::{CardContent, CardRow, CardStat};
        let lang = language.tip_lang();
        let provider = WIDGET_PROVIDERS[self.provider];
        let dark = self.appearance.is_dark(self.system_dark);
        let rows = self
            .visible_rows
            .into_iter()
            .enumerate()
            .filter(|&(_, show)| show)
            .map(|(index, _)| {
                let used = USED[index][self.provider];
                let percent = (100.0 - used).round() as i64;
                CardRow {
                    label: quota_period_label(lang, index == 1).into(),
                    value: remaining_quota_label(lang, percent),
                    remaining: Some((100.0 - used) / 100.0),
                    fill: self.appearance.bar_color(provider, used, dark),
                    detail: if index == 0 {
                        lang.pick(
                            "3 小时后重置 · 20:04",
                            "3시간 후 초기화 · 20:04",
                            "Resets in 3h · 20:04",
                        )
                    } else {
                        lang.pick(
                            "4 天后重置 · 11/28 20:04",
                            "4일 후 초기화 · 11/28 20:04",
                            "Resets in 4d · 11/28 20:04",
                        )
                    }
                    .into(),
                    emphasized: index == 0,
                }
            })
            .collect();
        let extras = self
            .ticket(language)
            .map(|(value, detail)| CardStat {
                label: reset_ticket_label(lang).into(),
                value,
                detail: Some(detail),
            })
            .into_iter()
            .collect();
        let mut stats = Vec::new();
        if self.popup.all_time_usage {
            stats.push(CardStat {
                label: if self.provider == 0 {
                    lang.pick("普通 token", "일반 토큰", "Regular tokens")
                } else {
                    lang.pick("token", "토큰", "Tokens")
                }
                .into(),
                value: "12.4M".into(),
                detail: Some(
                    lang.pick(
                        "输入 8.2M · 输出 4.2M",
                        "입력 8.2M · 출력 4.2M",
                        "Input 8.2M · Output 4.2M",
                    )
                    .into(),
                ),
            });
            if self.provider == 0 {
                stats.push(CardStat {
                    label: lang.pick("缓存 token", "캐시 토큰", "Cache tokens").into(),
                    value: "42M".into(),
                    detail: Some(
                        lang.pick(
                            "读取 40M · 写入 2M",
                            "읽기 40M · 쓰기 2M",
                            "Read 40M · Write 2M",
                        )
                        .into(),
                    ),
                });
            }
            stats.push(CardStat {
                label: lang
                    .pick("按 API 价格估算", "API 환산 비용", "At API prices")
                    .into(),
                value: "≈ $18.40".into(),
                detail: None,
            });
        }
        CardContent {
            provider,
            title: self.provider_name().into(),
            rows,
            extras,
            stats_title: self.popup.all_time_usage.then(|| {
                lang.pick("累计用量", "누적 사용량", "All-time usage")
                    .into()
            }),
            stats,
            warning: None,
            hint: (!self.appearance.hide_provider_logos).then(|| {
                language
                    .strings()
                    .open_app
                    .replace("{app}", ["Claude", "Codex", "Antigravity"][self.provider])
            }),
            dark,
            language,
            scale,
        }
    }

    fn ticket(self, language: LanguageId) -> Option<(String, String)> {
        let lang = language.tip_lang();
        let (value, detail) = match self.provider {
            0 => (
                lang.pick("剩余 1 次", "1회 남음", "1 left"),
                lang.pick("现在可用", "지금 사용 가능", "usable now"),
            ),
            1 => (
                lang.pick("2 张", "2개", "2 saved"),
                lang.pick("现在可用 1 张", "지금 사용 가능 1개", "1 usable now"),
            ),
            _ => return None,
        };
        self.popup
            .reset_tickets
            .then(|| (value.into(), detail.into()))
    }

    pub(super) fn tooltip(self, language: LanguageId) -> String {
        let lang = language.tip_lang();
        let mut lines = vec![
            lang.pick("上次刷新 · 16:42\n下次刷新 · 16:57\n5 小时额度重置 · 2026-11-22 20:04\n周额度重置 · 2026-11-28 20:04",
                      "마지막 새로 고침 · 16:42\n다음 새로 고침 · 16:57\n5시간 한도 초기화 · 2026-11-22 20:04\n주간 한도 초기화 · 2026-11-28 20:04",
                      "Last refresh · 16:42\nNext refresh · 16:57\n5-hour reset · 2026-11-22 20:04\nWeekly reset · 2026-11-28 20:04").into(),
        ];
        if let Some((value, detail)) = self.ticket(language) {
            lines.push(format!("{} · {value} ({detail})", reset_ticket_label(lang)));
        }
        if self.popup.all_time_usage {
            lines.push(
                match self.provider {
                    0 => lang.pick(
                        "累计 · 普通 12.4M · 缓存 42M · ≈ $18.40",
                        "누적 · 일반 12.4M · 캐시 42M · ≈ $18.40",
                        "All-time · 12.4M regular · 42M cache · ≈ $18.40",
                    ),
                    _ => lang.pick(
                        "累计 · 12.4M token · ≈ $18.40",
                        "누적 · 12.4M 토큰 · ≈ $18.40",
                        "All-time · 12.4M tokens · ≈ $18.40",
                    ),
                }
                .into(),
            );
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "set CODEX_APPEARANCE_PREVIEW_DIR to render appearance fixtures"]
    fn render_appearance_previews() {
        let directory =
            PathBuf::from(std::env::var("CODEX_APPEARANCE_PREVIEW_DIR").expect("output directory"));
        std::fs::create_dir_all(&directory).unwrap();
        let sizes = [FontSize::Px12, FontSize::Px14, FontSize::Px16];
        let thicknesses = [
            BarThickness::Thin,
            BarThickness::Medium,
            BarThickness::Thick,
        ];
        for (style_index, style) in [
            BarStyle::Continuous,
            BarStyle::Segmented,
            BarStyle::Dots,
            BarStyle::Battery,
        ]
        .into_iter()
        .enumerate()
        {
            for (thin_index, thickness) in thicknesses.into_iter().enumerate() {
                let size = sizes[(style_index + thin_index) % sizes.len()];
                for color_mode in [ColorMode::Brand, ColorMode::Remaining, ColorMode::Single] {
                    for dark in [false, true] {
                        let appearance = Appearance {
                            palette: if dark {
                                Palette::HighContrastDark
                            } else {
                                Palette::HighContrastLight
                            },
                            bar_style: style,
                            bar_thickness: thickness,
                            font_size: size,
                            color_mode,
                            ..Appearance::default()
                        };
                        let background = if dark { "dark" } else { "light" };
                        let name = format!(
                            "{style:?}-{thickness:?}-{}-{color_mode:?}-{background}.bmp",
                            size.px()
                        );
                        render_fixture(&directory.join(name), appearance, dark);
                    }
                }
            }
        }
        for dark in [false, true] {
            for style in [BarStyle::Battery, BarStyle::Dots] {
                let appearance = Appearance {
                    bar_style: style,
                    bar_thickness: BarThickness::Thick,
                    font_size: FontSize::Px16,
                    ..Appearance::default()
                };
                let background = if dark { "dark" } else { "light" };
                render_fixture(
                    &directory.join(format!("{style:?}-system-{background}.bmp")),
                    appearance,
                    dark,
                );
            }
        }
        for (language, reset_time_display) in [
            (LanguageId::SimplifiedChinese, ResetTimeDisplay::Countdown),
            (LanguageId::SimplifiedChinese, ResetTimeDisplay::Clock),
            (LanguageId::English, ResetTimeDisplay::Clock),
        ] {
            for (font_size, dark) in [(FontSize::Px12, true), (FontSize::Px16, false)] {
                let appearance = Appearance {
                    bar_style: BarStyle::Battery,
                    bar_thickness: BarThickness::Thin,
                    font_size,
                    hide_period_labels: true,
                    percent_inside_battery: true,
                    reset_time_display,
                    ..Appearance::default()
                };
                let name = format!(
                    "compact-{language:?}-{reset_time_display:?}-{}.bmp",
                    font_size.px()
                );
                render_fixture_in_language(&directory.join(name), appearance, dark, language);
            }
        }
    }

    fn render_fixture(path: &std::path::Path, appearance: Appearance, dark: bool) {
        render_fixture_in_language(path, appearance, dark, LanguageId::SimplifiedChinese);
    }

    fn render_fixture_in_language(
        path: &std::path::Path,
        appearance: Appearance,
        dark: bool,
        language: LanguageId,
    ) {
        let width = total_widget_width_for(3, language, appearance);
        let height = sc(WIDGET_HEIGHT);
        unsafe {
            let dc = CreateCompatibleDC(HDC::default());
            assert!(!dc.is_invalid());
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let old = SelectObject(dc, bitmap);
            let content = sample(
                WidgetSample {
                    appearance,
                    system_dark: dark,
                    mode: QuotaDisplayMode::Remaining,
                    providers: [true; 3],
                    visible_rows: [true; 2],
                },
                language,
            );
            paint_content(dc, width, height, &content);
            let _ = GdiFlush();
            let pixels =
                std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
            check_fixture(path, pixels, width, height, &content);
            let original = pixels.to_vec();
            apply_widget_alpha(pixels, appearance, dark);
            let (background, _, _) = appearance_colors(appearance, dark);
            for (&before, &after) in original.iter().zip(pixels.iter()) {
                let rgb = before & 0x00FFFFFF;
                let expected =
                    if appearance.palette == Palette::System && rgb == dib_rgb(background) {
                        0x01000000
                    } else {
                        0xFF000000 | rgb
                    };
                assert_eq!(after, expected, "{}", path.display());
            }
            // BMP viewers often discard alpha. Composite the backdrop onto its sample taskbar color.
            let mut bmp = Vec::with_capacity(54 + pixels.len() * 4);
            bmp.extend_from_slice(b"BM");
            bmp.extend_from_slice(&(54u32 + pixels.len() as u32 * 4).to_le_bytes());
            bmp.extend_from_slice(&[0u8; 4]);
            bmp.extend_from_slice(&54u32.to_le_bytes());
            bmp.extend_from_slice(&40u32.to_le_bytes());
            bmp.extend_from_slice(&width.to_le_bytes());
            bmp.extend_from_slice(&(-height).to_le_bytes());
            bmp.extend_from_slice(&1u16.to_le_bytes());
            bmp.extend_from_slice(&32u16.to_le_bytes());
            bmp.extend_from_slice(&[0u8; 24]);
            for pixel in original {
                bmp.extend_from_slice(&(0xFF000000 | pixel).to_le_bytes());
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
            std::fs::write(path, bmp).unwrap();
        }
    }

    fn dib_rgb(color: Color) -> u32 {
        u32::from(color.r) << 16 | u32::from(color.g) << 8 | u32::from(color.b)
    }

    fn check_fixture(
        path: &std::path::Path,
        pixels: &[u32],
        width: i32,
        height: i32,
        content: &WidgetContent<'_>,
    ) {
        let appearance = content.appearance;
        let dark = content.system_dark;
        let (background, _, _) = appearance_colors(appearance, dark);
        let bg = dib_rgb(background);
        let pixel = |x, y| pixels[(y * width + x) as usize] & 0x00FFFFFF;
        let (label_width, text_width) = usage_layout_widths(content.language, appearance, false);
        let segments = row_bar_segment_count(3);
        let bar_width = usage_bar_width(segments, appearance);
        let model_width =
            model_usage_width(segments, text_width, appearance) + sc(MODEL_RIGHT_MARGIN);
        let bar_left = sc(LEFT_DIVIDER_W)
            + sc(DIVIDER_RIGHT_MARGIN)
            + period_label_column_width(label_width, appearance)
            + provider_mark_width(appearance);
        let row_height = appearance.row_height();
        let gap = (height - 2 * row_height).clamp(0, sc(5));
        let row_top = (height - 2 * row_height - gap) / 2;
        let bar_height = drawn_bar_height(appearance, row_height);
        let inset = (row_height - bar_height) / 2;

        for (column, provider) in WIDGET_PROVIDERS.into_iter().enumerate() {
            let left = bar_left + column as i32 * model_width;
            let text_left = left + bar_width + sc(BAR_RIGHT_MARGIN);
            for (row, values) in content.used.iter().enumerate() {
                let top = row_top + row as i32 * (row_height + gap);
                let bar = top + inset..top + inset + bar_height;
                let accent = dib_rgb(appearance.bar_color(provider, values[column], dark));
                let mut lit_pixels = 0;
                for y in top..top + row_height {
                    for x in left..left + bar_width {
                        let color = pixel(x, y);
                        assert!(
                            bar.contains(&y) || color == bg,
                            "bar outside its vertical bounds in {}",
                            path.display()
                        );
                        if !appearance.shows_percent_in_battery() {
                            assert_ne!(color, 0, "black pixel in bar of {}", path.display());
                        }
                        lit_pixels += usize::from(color == accent);
                    }
                }
                assert!(lit_pixels > 0, "missing fill in {}", path.display());
                let ink_x: Vec<_> = (text_left..text_left + text_width)
                    .filter(|&x| (top..top + row_height).any(|y| pixel(x, y) != bg))
                    .collect();
                assert!(
                    !ink_x.is_empty(),
                    "missing percentage in {}",
                    path.display()
                );
                assert!(
                    ink_x.last().unwrap() < &(text_left + text_width - 1),
                    "text reaches right edge in {}",
                    path.display()
                );
                for y in [top, top + row_height - 1] {
                    assert!(
                        (text_left..text_left + text_width).all(|x| pixel(x, y) == bg),
                        "text reaches row edge in {}",
                        path.display()
                    );
                }
            }
        }
    }
}
