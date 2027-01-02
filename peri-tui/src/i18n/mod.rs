use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use fluent::FluentResource;
use fluent_bundle::{FluentArgs, FluentBundle, FluentValue};
use parking_lot::RwLock;

const EN_FTL: &str = include_str!("../../locales/en/main.ftl");
const ZH_CN_FTL: &str = include_str!("../../locales/zh-CN/main.ftl");

thread_local! {
    static LC: RefCell<LcRegistry> = RefCell::new(LcRegistry::new(None));
}

/// 进程 UI 语言。FluentBundle 非 Send 只能留在 thread_local，后台任务
/// （如 ACP bridge）通过该值临时切到 UI locale 再翻译。
static UI_LANGUAGE: OnceLock<RwLock<Arc<str>>> = OnceLock::new();

fn ui_language_store() -> &'static RwLock<Arc<str>> {
    UI_LANGUAGE.get_or_init(|| RwLock::new(Arc::from("en")))
}

// ---------------------------------------------------------------------------
// 公开 API——组件中直接调用
// ---------------------------------------------------------------------------

/// 初始化 thread_local LcRegistry（entry.rs 启动时调用一次）。
pub fn init(lang: Option<&str>) {
    LC.with(|lc| *lc.borrow_mut() = LcRegistry::new(lang));
}

/// 将当前线程的 locale 发布为进程 UI 语言，供后台任务翻译使用。
pub(crate) fn bind_ui_language() {
    let lang = current_language();
    *ui_language_store().write() = lang;
}

fn ui_language() -> Arc<str> {
    Arc::clone(&ui_language_store().read())
}

/// 在后台线程按已发布的 UI 语言执行翻译或渲染，结束后恢复该线程原 locale。
pub(crate) fn with_ui_language<T>(run: impl FnOnce() -> T) -> T {
    let lang = ui_language();
    with_language(&lang, run).expect("published UI language exists in the registry")
}

pub(crate) fn current_language() -> Arc<str> {
    LC.with(|lc| Arc::clone(&lc.borrow().current_lang))
}

/// Use the UI locale while calculating layout on a bridge worker. Restore that thread's
/// own locale afterwards, including during unwinding. This doesn't publish a language change.
pub(crate) fn with_language<T>(lang: &str, render: impl FnOnce() -> T) -> Option<T> {
    struct Restore(Arc<str>);
    impl Drop for Restore {
        fn drop(&mut self) {
            LC.with(|lc| {
                let _ = lc.borrow_mut().switch(&self.0);
            });
        }
    }
    let previous = current_language();
    if previous.as_ref() == lang {
        return Some(render());
    }
    LC.with(|lc| lc.borrow_mut().switch(lang)).ok()?;
    let _restore = Restore(previous);
    Some(render())
}

/// 切换语言并递增 LANG_VERSION，触发所有订阅组件重渲染。
pub fn switch(lang: &str) {
    let switched = LC.with(|lc| match lc.borrow_mut().switch(lang) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("i18n switch failed: {e}");
            false
        }
    });
    if switched {
        bind_ui_language();
    }
    crate::kit::atoms::LANG_VERSION.set(crate::kit::atoms::LANG_VERSION.get().wrapping_add(1));
}

/// 翻译 key（无参数）。
/// 组件需先 `hooks.use_atom(&LANG_VERSION)` 订阅以实现语言切换时自动重渲染。
pub fn tr(key: &str) -> String {
    LC.with(|lc| lc.borrow().tr(key))
}

/// 翻译 key（带参数）。
pub fn tr_args(key: &str, args: &[(String, FluentValue<'_>)]) -> String {
    LC.with(|lc| lc.borrow().tr_args(key, args))
}

// ---------------------------------------------------------------------------
// LcRegistry
// ---------------------------------------------------------------------------

pub struct LcRegistry {
    current_lang: Arc<str>,
    bundles: HashMap<String, FluentBundle<FluentResource>>,
}

impl LcRegistry {
    #[must_use]
    pub fn new(lang: Option<&str>) -> Self {
        let mut bundles = HashMap::new();
        bundles.insert("en".to_string(), Self::create_bundle("en", EN_FTL));
        bundles.insert("zh-CN".to_string(), Self::create_bundle("zh-CN", ZH_CN_FTL));

        let current_lang = match lang {
            Some(l) if bundles.contains_key(l) => l.to_string(),
            Some(l) => {
                tracing::warn!("unsupported language '{}', falling back to 'en'", l);
                "en".to_string()
            }
            None => "en".to_string(),
        };

        Self {
            current_lang: current_lang.into(),
            bundles,
        }
    }

    fn create_bundle(lang: &str, source: &str) -> FluentBundle<FluentResource> {
        let langid = match lang {
            "en" => unic_langid::langid!("en"),
            "zh-CN" => unic_langid::langid!("zh-CN"),
            _ => unic_langid::langid!("en"),
        };
        let resource = FluentResource::try_new(source.to_string()).expect("FTL parse error");
        let mut bundle = FluentBundle::new(vec![langid]);
        bundle
            .add_resource(resource)
            .expect("Failed to add FTL resource");
        bundle.set_use_isolating(false);
        bundle
    }

    pub fn tr(&self, key: &str) -> String {
        self.format_key(key, None)
    }

    pub fn tr_args(&self, key: &str, args: &[(String, FluentValue<'_>)]) -> String {
        let mut fa = FluentArgs::new();
        for (k, v) in args {
            fa.set(k.as_str(), v.clone());
        }
        self.format_key(key, Some(&fa))
    }

    fn format_key(&self, key: &str, args: Option<&FluentArgs<'_>>) -> String {
        if let Some(value) = self.format_in_bundle(&self.current_lang, key, args) {
            return value;
        }
        if self.current_lang.as_ref() != "en"
            && let Some(value) = self.format_in_bundle("en", key, args)
        {
            return value;
        }
        key.to_string()
    }

    fn format_in_bundle(
        &self,
        lang: &str,
        key: &str,
        args: Option<&FluentArgs<'_>>,
    ) -> Option<String> {
        let bundle = self.bundles.get(lang)?;
        let msg = bundle.get_message(key)?;
        let pattern = msg.value()?;
        let mut errors = vec![];
        let value = bundle.format_pattern(pattern, args, &mut errors);
        if !errors.is_empty() {
            tracing::warn!("FTL format errors for key '{}': {:?}", key, errors);
        }
        Some(value.to_string())
    }

    pub fn switch(&mut self, lang: &str) -> anyhow::Result<()> {
        if self.bundles.contains_key(lang) {
            self.current_lang = Arc::from(lang);
            Ok(())
        } else {
            Err(anyhow::anyhow!("unsupported language: {}", lang))
        }
    }

    pub fn available_langs(&self) -> Vec<&str> {
        self.bundles.keys().map(|s| s.as_str()).collect()
    }

    #[must_use]
    pub fn current_lang(&self) -> &str {
        self.current_lang.as_ref()
    }
}

impl Default for LcRegistry {
    fn default() -> Self {
        Self::new(None)
    }
}

use std::fmt;
use std::fmt::{Debug, Formatter};

impl Debug for LcRegistry {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LcRegistry")
            .field("current_lang", &self.current_lang)
            .field("language_count", &self.bundles.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    include!("mod_test.rs");
}
