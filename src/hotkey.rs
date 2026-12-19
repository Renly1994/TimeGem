// 用户指定的回看快捷键：按键的识别、显示与占用检查。
use windows_sys::Win32::{
    Foundation::HWND,
    UI::Input::KeyboardAndMouse::*,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: u32,
    pub key: u32,
}
impl Default for Hotkey {
    fn default() -> Self {
        Self { mods: MOD_CONTROL | MOD_ALT, key: VK_F8 as u32 }
    }
}

fn key_name(key: u32) -> Option<String> {
    let k = key as u16;
    Some(match k {
        0x30..=0x39 | 0x41..=0x5a => (key as u8 as char).to_string(),
        VK_F1..=VK_F24 => format!("F{}", k - VK_F1 + 1),
        VK_NUMPAD0..=VK_NUMPAD9 => format!("小键盘 {}", k - VK_NUMPAD0),
        VK_SPACE => "空格".into(),
        VK_LEFT => "←".into(),
        VK_RIGHT => "→".into(),
        VK_UP => "↑".into(),
        VK_DOWN => "↓".into(),
        VK_HOME => "Home".into(),
        VK_END => "End".into(),
        VK_PRIOR => "PgUp".into(),
        VK_NEXT => "PgDn".into(),
        VK_INSERT => "Insert".into(),
        VK_DELETE => "Delete".into(),
        VK_OEM_3 => "`".into(),
        VK_OEM_MINUS => "-".into(),
        VK_OEM_PLUS => "=".into(),
        _ => return None,
    })
}
fn mods_name(mods: u32) -> String {
    [(MOD_CONTROL, "Ctrl + "), (MOD_ALT, "Alt + "), (MOD_SHIFT, "Shift + ")]
        .iter()
        .filter(|m| mods & m.0 != 0)
        .map(|m| m.1)
        .collect()
}
// 当前按住的修饰键。
fn held() -> u32 {
    let down = |k: u16| unsafe { GetKeyState(k as i32) } < 0;
    [(VK_CONTROL, MOD_CONTROL), (VK_MENU, MOD_ALT), (VK_SHIFT, MOD_SHIFT), (VK_LWIN, MOD_WIN), (VK_RWIN, MOD_WIN)]
        .iter()
        .filter(|k| down(k.0))
        .fold(0, |a, k| a | k.1)
}
// 等待按键时显示的文字，随修饰键即时变化。
pub fn prompt() -> String {
    match held() & !MOD_WIN {
        0 => "请按下新的快捷键".into(),
        mods => mods_name(mods) + "…",
    }
}

impl Hotkey {
    pub const SUMMON: Self = Self { mods: MOD_CONTROL | MOD_ALT, key: VK_F9 as u32 };
    pub fn name(self) -> String {
        mods_name(self.mods) + &key_name(self.key).unwrap_or_default()
    }
    // F 键可以单独使用；其他键必须带 Ctrl 或 Alt，否则会影响正常打字。
    pub fn new(mods: u32, key: u32) -> Result<Self, &'static str> {
        if key_name(key).is_none() || mods & !(MOD_CONTROL | MOD_ALT | MOD_SHIFT) != 0 {
            return Err("这个键不能用，换一个试试");
        }
        let function = (VK_F1 as u32..=VK_F24 as u32).contains(&key);
        if !function && mods & (MOD_CONTROL | MOD_ALT) == 0 {
            return Err("请加上 Ctrl 或 Alt 一起按");
        }
        let shortcut = Self { mods, key };
        if shortcut == Self::SUMMON {
            return Err("Ctrl + Alt + F9 用于唤出宝石，请换一个组合");
        }
        Ok(shortcut)
    }
    // 返回 None 表示只按下了修饰键，继续等待。
    pub fn pressed(key: u32) -> Option<Result<Self, &'static str>> {
        if matches!(key as u16, VK_CONTROL | VK_MENU | VK_SHIFT | VK_LWIN | VK_RWIN) {
            return None;
        }
        Some(Self::new(held(), key))
    }
    pub unsafe fn register(self, window: HWND, id: i32) -> bool {
        RegisterHotKey(window, id, self.mods | MOD_NOREPEAT, self.key) != 0
    }
    // 试着注册一次，看是否已被其他软件占用。
    pub unsafe fn free(self, window: HWND) -> bool {
        const TRIAL: i32 = 99;
        self.register(window, TRIAL) && UnregisterHotKey(window, TRIAL) != 0
    }
    pub fn encode(self) -> String {
        format!("{} {}", self.mods, self.key)
    }
    pub fn decode(text: &str) -> Option<Self> {
        let (mods, key) = text.split_once(' ')?;
        Self::new(mods.parse().ok()?, key.parse().ok()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn setup_reserves_the_summon_key() {
        assert!(Hotkey::new(MOD_CONTROL | MOD_ALT, VK_F9 as u32).is_err());
        assert_eq!(Hotkey::decode("3 120"), None);
    }
    #[test]
    fn names_rules_and_storage() {
        assert_eq!(Hotkey::default().name(), "Ctrl + Alt + F8");
        assert_eq!(Hotkey::new(0, VK_F9 as u32).unwrap().name(), "F9");
        assert!(Hotkey::new(0, b'R' as u32).is_err());
        assert!(Hotkey::new(MOD_SHIFT, b'R' as u32).is_err());
        assert!(Hotkey::new(MOD_CONTROL, VK_RETURN as u32).is_err());
        assert!(Hotkey::new(MOD_WIN, VK_F9 as u32).is_err());
        let k = Hotkey::new(MOD_ALT | MOD_SHIFT, b'R' as u32).unwrap();
        assert_eq!(k.name(), "Alt + Shift + R");
        assert_eq!(Hotkey::decode(&k.encode()), Some(k));
        assert_eq!(Hotkey::decode("0 65"), None);
        assert_eq!(Hotkey::decode("x"), None);
    }
}
