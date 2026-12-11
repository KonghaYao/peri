//! composer 附件与插件标签渲染。

use super::*;

/// 单张图片：标签使用稳定的 `[Image #n]` 编号，不再只显示 `@ 1 个文件`。
#[test]
#[serial]
fn test_composer_label_single_image_attachment() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    assert_eq!(
        render::build_attachments_label(&[png_attachment()]).as_deref(),
        Some("[Image #1]")
    );
}

/// 多张图片：逐张可区分（序号与提交顺序一致）。
#[test]
#[serial]
fn test_composer_label_multiple_images_are_distinguishable() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let attachments = vec![png_attachment(), png_attachment(), png_attachment()];
    assert_eq!(
        render::build_attachments_label(&attachments).as_deref(),
        Some("[Image #1] · [Image #2] · [Image #3]")
    );
}

/// 超过 [`ATTACHMENT_NAMES_MAX`] 张：列前 3 个标签后以 `…` 截断。
#[test]
#[serial]
fn test_composer_label_caps_listed_names() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let attachments = vec![
        png_attachment(),
        png_attachment(),
        png_attachment(),
        png_attachment(),
    ];
    assert_eq!(
        render::build_attachments_label(&attachments).as_deref(),
        Some("[Image #1] · [Image #2] · [Image #3] · …")
    );
}

/// 非图片附件保持原计数文案（本次只改图片呈现）。
#[test]
#[serial]
fn test_composer_label_non_image_keeps_file_count() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let doc = PendingAttachment::image("application/pdf", "AQID");
    assert_eq!(
        render::build_attachments_label(&[doc]).as_deref(),
        Some("@ 1 个文件")
    );
    assert_eq!(render::build_attachments_label(&[]), None);
}

/// 插件选择标签只列插件 ID，空选择不产生标签。
#[test]
#[serial]
fn test_composer_plugin_label_lists_selected_ids() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    assert_eq!(
        render::build_plugin_label(&[
            peri_acp_types::session::PluginSelection::new("alpha"),
            peri_acp_types::session::PluginSelection::new("beta@market"),
        ])
        .as_deref(),
        Some("插件: alpha · beta@market")
    );
    assert_eq!(render::build_plugin_label(&[]), None);
}

/// 插件选择在附件之前，两者都存在时共用一个标签行。
#[test]
#[serial]
fn test_composer_tags_put_plugin_selection_before_attachments() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    assert_eq!(
        render::build_composer_tags(
            render::build_plugin_label(&[peri_acp_types::session::PluginSelection::new("alpha")]),
            render::build_attachments_label(&[png_attachment()]),
            80,
        )
        .as_deref(),
        Some("插件: alpha · [Image #1]")
    );
    assert_eq!(render::build_composer_tags(None, None, 80), None);
}

/// 40 列 composer + 两个长插件 ID：插件标签截断，附件提示必须仍在行尾可见，
/// 不能被插件 ID 挤出或被右侧资源线覆盖。
#[test]
#[serial]
fn test_composer_tags_keep_attachment_visible_in_narrow_composer() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let plugin = render::build_plugin_label(&[
        peri_acp_types::session::PluginSelection::new("alpha-tools@market"),
        peri_acp_types::session::PluginSelection::new("beta-tools@market"),
    ]);
    let attachment = render::build_attachments_label(&[png_attachment()]);
    // 40 列 composer 减去右侧 " MEM 512MB "（11 列）与左右各 1 列 padding。
    let tags = render::build_composer_tags(plugin, attachment, 27)
        .expect("插件与附件同时存在时必须生成标签");
    assert!(
        tags.ends_with("[Image #1]"),
        "附件提示必须保留在行尾: {tags:?}"
    );
    assert!(tags.contains('…'), "插件 ID 放不下时应截断: {tags:?}");

    let block = render::build_composer_block(
        false,
        "",
        Some(&tags),
        Some(Line::from(" MEM 512MB ")),
        false,
        true,
        40,
    );
    let rows = render_block_text(&block, 40, 3);
    assert!(
        rows[2].replace(' ', "").contains("[Image"),
        "40 列下附件提示必须可见: {:?}",
        rows[2]
    );
    assert!(
        rows[2].contains("MEM 512MB"),
        "右侧资源线必须保留: {:?}",
        rows[2]
    );
}

/// 标签 + 边框：composer 底栏确实显示图片标签（端到端，不只测生成函数）。
#[test]
#[serial]
fn test_composer_block_renders_image_attachment_label() {
    crate::kit::atoms::init_atoms();
    i18n::init(Some("zh-CN"));
    let label = render::build_attachments_label(&[png_attachment(), png_attachment()])
        .expect("两张图片应有标签");
    let block = render::build_composer_block(false, "session", Some(&label), None, true, true, 80);
    let rows = render_block_text(&block, 80, 4);
    // 逐格取样会为宽字符补位（CJK 后跟空格），比较前先去空白。
    let left = rows[3].replace(' ', "");
    assert!(
        left.contains("[Image#1]·[Image#2]"),
        "title_bottom 左栏应显示图片标签，实际: {:?}",
        rows[3]
    );
    assert!(
        !left.contains("个文件"),
        "图片附件不再显示文件计数，实际: {:?}",
        rows[3]
    );
}

/// 新增文案两种语言都落地（缺键会回退成 key 本身）。
#[test]
fn test_attachment_label_keys_localized_in_both_locales() {
    for lang in ["en", "zh-CN"] {
        let lc = i18n::LcRegistry::new(Some(lang));
        let name = lc.tr_args(
            "attachment-image-name",
            &[("index".to_string(), FluentValue::from(1u64))],
        );
        assert_ne!(
            name, "attachment-image-name",
            "{lang}: 缺 attachment-image-name"
        );
        assert!(name.contains('1'), "{lang}: 序号未代入（{name}）");

        let meta = lc.tr_args(
            "user-attachment-image-meta",
            &[
                ("name".to_string(), FluentValue::from(name.clone())),
                ("size".to_string(), FluentValue::from("1.0 KB")),
            ],
        );
        assert_ne!(
            meta, "user-attachment-image-meta",
            "{lang}: 缺 user-attachment-image-meta"
        );
        assert!(
            meta.contains(&name) && meta.contains("1.0 KB"),
            "{lang}: {meta}"
        );
    }
}

#[test]
fn composer_row_cap_respects_degraded_mode_and_remaining_space() {
    assert_eq!(super::effective_max_editor_rows(None, None), 10);
    assert_eq!(super::effective_max_editor_rows(Some(2), None), 2);
    assert_eq!(super::effective_max_editor_rows(None, Some(4)), 4);
    assert_eq!(
        super::effective_max_editor_rows(Some(2), Some(5)),
        2,
        "降级上限更小时取降级上限"
    );
    assert_eq!(
        super::effective_max_editor_rows(None, Some(0)),
        1,
        "剩余空间不足时 composer 至少保留一行"
    );
}

#[test]
fn composer_click_uses_the_rendered_viewport_window() {
    let text = "1\n2\n3\n4\n5";
    let wrap = peri_tui_components::textarea::wrap_text(text, text.chars().count(), 80);
    assert_eq!(wrap.total_visual_rows, 5);
    // 可见 3 行时窗口以光标行（4）为中心 → [2,5)：点击第 0 行对应文本第 2 行。
    assert_eq!(super::clicked_visual_row(&wrap, 0, 3), Some(2));
    assert_eq!(super::clicked_visual_row(&wrap, 2, 3), Some(4));
    assert_eq!(
        super::clicked_visual_row(&wrap, 3, 3),
        None,
        "窗口外的填充行不映射到文本"
    );
    // 放得下时窗口从 0 开始，点击行即文本行。
    assert_eq!(super::clicked_visual_row(&wrap, 0, 10), Some(0));
    assert_eq!(super::clicked_visual_row(&wrap, 4, 10), Some(4));
}
