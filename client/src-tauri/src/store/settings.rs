//! 本机设置读写（data-model §3.3）。
//!
//! 三条纪律，都在这里落地：
//!
//! 1. **缺省值只定义一份**（决策 D10）。前端拿到什么渲染什么，Rust 之外的任何一层
//!    都不许再写一套默认值——两份默认必然漂移，症状是"清库后界面样式与设置页显示不一致"。
//! 2. **校验在写库之前**。`fontSize=99` 这种值一旦落库，下次启动界面就会炸在
//!    "字号计算"这种离用户操作很远的地方；拒绝它并返回结构化错误码，界面才能指出哪一项不对。
//! 3. **读取容忍脏数据**。库里可能留着旧版本写进去的非法值（或手工改过），
//!    读的时候逐项校验，不合法的项退回缺省值——为了一个字段把整份设置读不出来不值得。

use mongodb::bson::{doc, Bson, Document};
use serde::{Deserialize, Serialize};

use super::{LocalStore, StoreError};

/// 缺省主题。深色是产品第一形态（AGENTS §5）。
pub const DEFAULT_THEME: &str = "dark";
/// 缺省字号（`--fs-md` 的基准，等于 1.0 倍）。
pub const DEFAULT_FONT_SIZE: i64 = 13;
/// 缺省聊天背景。
pub const DEFAULT_WALLPAPER: &str = "plain";
/// 缺省提示音开关。
pub const DEFAULT_SOUND_ON: bool = true;
/// 缺省发送键。
pub const DEFAULT_SEND_KEY: &str = "Enter";

/// 字号下限。低于 12px 正文在这个窗口密度下已经不可读。
pub const FONT_SIZE_MIN: i64 = 12;
/// 字号上限。再大就会出现气泡与输入区互相挤压，而不是"字更大"。
pub const FONT_SIZE_MAX: i64 = 20;

/// 主题取值。
const THEMES: [&str; 2] = ["dark", "light"];
/// 聊天背景取值。
const WALLPAPERS: [&str; 3] = ["plain", "grid", "tint"];
/// 发送键取值。与协议无关，纯界面偏好，取值大小写敏感（前端按字符串分支）。
const SEND_KEYS: [&str; 2] = ["Enter", "Ctrl+Enter"];

/// 一份完整的本机设置。
///
/// 这是**唯一**的缺省值来源：`Default` 与前端第一次渲染都以此为准。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// `dark` / `light`。
    pub theme: String,
    /// 12–20，基准 13 = 1.0 倍。
    pub font_size: i64,
    /// `plain` / `grid` / `tint`。
    pub wallpaper: String,
    /// 新消息提示音。
    pub sound_on: bool,
    /// `Enter` / `Ctrl+Enter`。
    pub send_key: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME.to_owned(),
            font_size: DEFAULT_FONT_SIZE,
            wallpaper: DEFAULT_WALLPAPER.to_owned(),
            sound_on: DEFAULT_SOUND_ON,
            send_key: DEFAULT_SEND_KEY.to_owned(),
        }
    }
}

/// 部分更新。`None` 表示"这一项不动"。
///
/// 用部分更新而不是全量覆盖：设置页是"改哪个发哪个"，
/// 全量提交会把"用户 A 在两秒前改的主题"用"我打开页面时读到的主题"覆盖回去。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    /// 主题。
    pub theme: Option<String>,
    /// 字号。
    pub font_size: Option<i64>,
    /// 聊天背景。
    pub wallpaper: Option<String>,
    /// 提示音开关。
    pub sound_on: Option<bool>,
    /// 发送键。
    pub send_key: Option<String>,
}

impl SettingsPatch {
    /// 是否一项都没改。空补丁按"客户端 bug"处理，不写库也不报错。
    pub fn is_empty(&self) -> bool {
        self.theme.is_none()
            && self.font_size.is_none()
            && self.wallpaper.is_none()
            && self.sound_on.is_none()
            && self.send_key.is_none()
    }

    /// 把补丁叠到 `base` 上，逐项校验。
    ///
    /// 返回的字段名是**线上驼峰名**（`fontSize`），直接给前端做内联定位用；
    /// 用 `&'static str` 而不是 `String`：错误码与字段名都是有限集合，不需要分配。
    pub fn apply_to(&self, base: &Settings) -> Result<Settings, InvalidSetting> {
        let mut next = base.clone();

        if let Some(theme) = &self.theme {
            if !THEMES.contains(&theme.as_str()) {
                return Err(InvalidSetting::new("theme", "主题只能是深色或浅色"));
            }
            next.theme = theme.clone();
        }

        if let Some(font_size) = self.font_size {
            if !(FONT_SIZE_MIN..=FONT_SIZE_MAX).contains(&font_size) {
                return Err(InvalidSetting::new("fontSize", "字号需在 12–20 之间"));
            }
            next.font_size = font_size;
        }

        if let Some(wallpaper) = &self.wallpaper {
            if !WALLPAPERS.contains(&wallpaper.as_str()) {
                return Err(InvalidSetting::new("wallpaper", "未知的聊天背景"));
            }
            next.wallpaper = wallpaper.clone();
        }

        if let Some(sound_on) = self.sound_on {
            next.sound_on = sound_on;
        }

        if let Some(send_key) = &self.send_key {
            if !SEND_KEYS.contains(&send_key.as_str()) {
                return Err(InvalidSetting::new(
                    "sendKey",
                    "发送键只能是 Enter 或 Ctrl+Enter",
                ));
            }
            next.send_key = send_key.clone();
        }

        Ok(next)
    }
}

/// 一项设置不合法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidSetting {
    /// 线上字段名（驼峰）。
    pub field: &'static str,
    /// 面向用户的说明。
    pub message: &'static str,
}

impl InvalidSetting {
    const fn new(field: &'static str, message: &'static str) -> Self {
        Self { field, message }
    }
}

impl LocalStore {
    /// 读设置。没有记录时返回缺省值（**不写库**：懒创建，没改过就不该有文档）。
    pub async fn load_settings(&self, owner_id: &str) -> Result<Settings, StoreError> {
        let found = self
            .settings()
            .find_one(doc! { "ownerId": owner_id })
            .await?;

        Ok(found
            .as_ref()
            .map(settings_from_document)
            .unwrap_or_default())
    }

    /// 全量写入（调用方已合并好补丁）。upsert：第一次改设置时插入。
    pub async fn save_settings(
        &self,
        owner_id: &str,
        settings: &Settings,
    ) -> Result<(), StoreError> {
        self.settings()
            .update_one(
                doc! { "ownerId": owner_id },
                doc! {
                    "$set": {
                        "theme": &settings.theme,
                        "fontSize": settings.font_size,
                        "wallpaper": &settings.wallpaper,
                        "soundOn": settings.sound_on,
                        "sendKey": &settings.send_key,
                    }
                },
            )
            .upsert(true)
            .await?;

        Ok(())
    }
}

/// `Document` → [`Settings`]。**逐项校验**，非法项退回缺省。
fn settings_from_document(document: &Document) -> Settings {
    let mut settings = Settings::default();

    if let Ok(theme) = document.get_str("theme") {
        if THEMES.contains(&theme) {
            settings.theme = theme.to_owned();
        }
    }

    // 兼容 Int32 与 Int64：驱动写入时按大小选类型，读取端不该假定某一种。
    let font_size = match document.get("fontSize") {
        Some(Bson::Int32(value)) => Some(i64::from(*value)),
        Some(Bson::Int64(value)) => Some(*value),
        _ => None,
    };
    if let Some(font_size) = font_size {
        if (FONT_SIZE_MIN..=FONT_SIZE_MAX).contains(&font_size) {
            settings.font_size = font_size;
        }
    }

    if let Ok(wallpaper) = document.get_str("wallpaper") {
        if WALLPAPERS.contains(&wallpaper) {
            settings.wallpaper = wallpaper.to_owned();
        }
    }

    if let Ok(sound_on) = document.get_bool("soundOn") {
        settings.sound_on = sound_on;
    }

    if let Ok(send_key) = document.get_str("sendKey") {
        if SEND_KEYS.contains(&send_key) {
            settings.send_key = send_key.to_owned();
        }
    }

    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_has_five_documented_values() {
        let settings = Settings::default();
        assert_eq!(settings.theme, "dark");
        assert_eq!(settings.font_size, 13);
        assert_eq!(settings.wallpaper, "plain");
        assert!(settings.sound_on);
        assert_eq!(settings.send_key, "Enter");
    }

    #[test]
    fn empty_patch_keeps_base() {
        let base = Settings::default();
        let next = SettingsPatch::default()
            .apply_to(&base)
            .expect("空补丁不该报错");
        assert_eq!(next, base);
        assert!(SettingsPatch::default().is_empty());
    }

    #[test]
    fn patch_changes_only_given_fields() {
        let base = Settings::default();
        let patch = SettingsPatch {
            theme: Some("light".to_owned()),
            ..Default::default()
        };
        let next = patch.apply_to(&base).expect("合法主题");
        assert_eq!(next.theme, "light");
        // 其余四项保持原值：部分更新不许顺手重置别的字段。
        assert_eq!(next.font_size, base.font_size);
        assert_eq!(next.sound_on, base.sound_on);
    }

    #[test]
    fn out_of_range_font_size_is_rejected() {
        let base = Settings::default();
        for value in [11, 99] {
            let patch = SettingsPatch {
                font_size: Some(value),
                ..Default::default()
            };
            let err = patch.apply_to(&base).expect_err("字号越界必须被拒");
            assert_eq!(err.field, "fontSize");
        }

        // 边界值 12 / 20 合法（用闭区间，不要写成 `12..20`）。
        for value in [FONT_SIZE_MIN, FONT_SIZE_MAX] {
            let patch = SettingsPatch {
                font_size: Some(value),
                ..Default::default()
            };
            assert_eq!(patch.apply_to(&base).expect("边界合法").font_size, value);
        }
    }

    #[test]
    fn unknown_enum_values_are_rejected() {
        let base = Settings::default();
        let cases = [
            SettingsPatch {
                theme: Some("sepia".to_owned()),
                ..Default::default()
            },
            SettingsPatch {
                wallpaper: Some("photo".to_owned()),
                ..Default::default()
            },
            SettingsPatch {
                send_key: Some("Space".to_owned()),
                ..Default::default()
            },
        ];

        for patch in cases {
            assert!(patch.apply_to(&base).is_err(), "未知取值必须被拒");
        }
    }

    #[test]
    fn dirty_document_falls_back_per_field() {
        // 模拟旧版本写进去的脏数据：主题与字号非法、其余正常。
        let document = doc! {
            "theme": "sepia",
            "fontSize": 99_i32,
            "wallpaper": "grid",
            "soundOn": false,
            "sendKey": "Ctrl+Enter",
        };

        let settings = settings_from_document(&document);
        assert_eq!(settings.theme, DEFAULT_THEME, "非法主题退回缺省");
        assert_eq!(settings.font_size, DEFAULT_FONT_SIZE, "非法字号退回缺省");
        // 合法字段必须保留：不能因为一个字段坏了就整份重置。
        assert_eq!(settings.wallpaper, "grid");
        assert!(!settings.sound_on);
        assert_eq!(settings.send_key, "Ctrl+Enter");
    }
}
