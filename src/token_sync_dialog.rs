use super::*;
use crate::token_sync::{self, SettingsError};
use windows::Win32::UI::Controls::EM_LIMITTEXT;

const DIALOG: usize = 401;
const ENDPOINT_LABEL: i32 = 410;
const ENDPOINT: i32 = 411;
const TOKEN_LABEL: i32 = 412;
const TOKEN: i32 = 413;
const HINT: i32 = 414;
const ENDPOINT_LIMIT: usize = 2048;
const TOKEN_LIMIT: usize = 128;

struct Dialog {
    lang: TipLang,
    theme: Theme,
    background: HBRUSH,
    input_background: HBRUSH,
}

pub(super) unsafe fn edit(owner: HWND, language: LanguageId, theme: Theme) {
    let Ok(module) = GetModuleHandleW(None) else {
        return;
    };
    let dialog = Dialog {
        lang: language.tip_lang(),
        theme,
        background: CreateSolidBrush(colorref(theme.background)),
        input_background: CreateSolidBrush(colorref(theme.card)),
    };
    let _ = DialogBoxParamW(
        HINSTANCE(module.0),
        PCWSTR(DIALOG as *const u16),
        owner,
        Some(dialog_proc),
        LPARAM((&dialog as *const Dialog) as isize),
    );
    let _ = DeleteObject(dialog.background);
    let _ = DeleteObject(dialog.input_background);
}

pub(super) fn show_error(owner: HWND, lang: TipLang, error: SettingsError) {
    let title = lang.pick("同步设置", "동기화 설정", "Sync settings");
    let message = match error {
        SettingsError::Endpoint => lang.pick(
            "请输入有效的 Worker HTTPS 地址。",
            "유효한 Worker HTTPS 주소를 입력하세요.",
            "Enter a valid HTTPS Worker address.",
        ),
        SettingsError::Token => lang.pick(
            "请输入 32 至 128 个字符的同步令牌。",
            "32~128자의 동기화 토큰을 입력하세요.",
            "Enter a sync token containing 32 to 128 letters, numbers, hyphens, or underscores.",
        ),
        SettingsError::Storage => lang.pick(
            "无法保存同步设置。",
            "동기화 설정을 저장할 수 없습니다.",
            "Could not save sync settings.",
        ),
    };
    show_error_message(owner, title, message);
}

unsafe fn set_field(hwnd: HWND, field: i32, text: &str) {
    let text = native_interop::wide_str(text);
    let _ = SetDlgItemTextW(hwnd, field, PCWSTR(text.as_ptr()));
}

unsafe fn read_field<const N: usize>(hwnd: HWND, field: i32) -> String {
    let mut buffer = [0u16; N];
    let length = GetDlgItemTextW(hwnd, field, &mut buffer) as usize;
    String::from_utf16_lossy(&buffer[..length])
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    if message == WM_INITDIALOG {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, lparam.0);
        let dialog = &*(lparam.0 as *const Dialog);
        let lang = dialog.lang;
        set_text(hwnd, lang.pick("同步设置", "동기화 설정", "Sync settings"));
        set_field(
            hwnd,
            ENDPOINT_LABEL,
            lang.pick(
                "Worker HTTPS 地址",
                "Worker HTTPS 주소",
                "Worker HTTPS address",
            ),
        );
        set_field(
            hwnd,
            TOKEN_LABEL,
            lang.pick("共享同步令牌", "공유 동기화 토큰", "Shared sync token"),
        );
        set_field(
            hwnd,
            IDOK.0,
            lang.pick("保存并同步", "저장 및 동기화", "Save and sync"),
        );
        set_field(hwnd, IDCANCEL.0, lang.pick("取消", "취소", "Cancel"));
        let endpoint = token_sync::configured_endpoint();
        set_field(
            hwnd,
            HINT,
            if endpoint.is_some() {
                lang.pick(
                    "如需保留此地址的同步令牌，请留空。",
                    "같은 주소에서 기존 토큰을 쓰려면 비워두세요.",
                    "Leave the token blank to keep it for the same host.",
                )
            } else {
                lang.pick(
                    "在每台电脑上使用相同的地址和令牌。",
                    "모든 기기에 같은 주소와 토큰을 입력하세요.",
                    "Use the same address and token on each PC.",
                )
            },
        );
        if let Some(endpoint) = endpoint {
            set_field(hwnd, ENDPOINT, &endpoint);
        }
        for (id, limit) in [(ENDPOINT, ENDPOINT_LIMIT), (TOKEN, TOKEN_LIMIT)] {
            if let Ok(control) = GetDlgItem(hwnd, id) {
                let _ = SendMessageW(control, EM_LIMITTEXT, WPARAM(limit), LPARAM(0));
            }
        }
        let dark = BOOL::from(dialog.theme.dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
        return 1;
    }
    let Some(dialog) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Dialog).as_ref() else {
        return 0;
    };
    match message {
        WM_COMMAND if wparam.0 as u16 == IDOK.0 as u16 => {
            let endpoint = read_field::<{ ENDPOINT_LIMIT + 1 }>(hwnd, ENDPOINT);
            let token = read_field::<{ TOKEN_LIMIT + 1 }>(hwnd, TOKEN);
            match token_sync::save_settings(&endpoint, &token) {
                Ok(()) => {
                    let _ = EndDialog(hwnd, IDOK.0 as isize);
                }
                Err(error) => show_error(hwnd, dialog.lang, error),
            }
            1
        }
        WM_COMMAND if wparam.0 as u16 == IDCANCEL.0 as u16 => {
            let _ = EndDialog(hwnd, IDCANCEL.0 as isize);
            1
        }
        WM_CTLCOLORDLG => dialog.background.0 as isize,
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let dc = HDC(wparam.0 as *mut _);
            let (background, brush) = if message == WM_CTLCOLOREDIT {
                (dialog.theme.card, dialog.input_background)
            } else {
                (dialog.theme.background, dialog.background)
            };
            SetTextColor(dc, colorref(dialog.theme.text));
            SetBkColor(dc, colorref(background));
            brush.0 as isize
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_dialog_uses_a_masked_token_field() {
        unsafe {
            let module = GetModuleHandleW(None).unwrap();
            let dialog = Dialog {
                lang: TipLang::Korean,
                theme: Theme::current(SettingsTheme::Light),
                background: HBRUSH::default(),
                input_background: HBRUSH::default(),
            };
            let hwnd = CreateDialogParamW(
                HINSTANCE(module.0),
                PCWSTR(DIALOG as *const u16),
                HWND::default(),
                Some(dialog_proc),
                LPARAM((&dialog as *const Dialog) as isize),
            )
            .unwrap();
            let field = GetDlgItem(hwnd, TOKEN).unwrap();
            assert_ne!(
                GetWindowLongPtrW(field, GWL_STYLE) & ES_PASSWORD as isize,
                0
            );
            assert!(read_field::<{ TOKEN_LIMIT + 1 }>(hwnd, TOKEN).is_empty());
            assert_eq!(read_field::<64>(hwnd, TOKEN_LABEL), "공유 동기화 토큰");
            DestroyWindow(hwnd).unwrap();
        }
    }
}
