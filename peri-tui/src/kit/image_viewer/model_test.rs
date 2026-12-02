//! 查看器共享类型：清理计划、状态文案与恢复目标默认值。

use crate::kit::image_view::{UploadId, UploadMedia};
use crate::kit::terminal_caps::{GraphicsProtocol, TerminalCaps};

use super::*;

fn caps(graphics: GraphicsProtocol) -> TerminalCaps {
    TerminalCaps {
        graphics,
        ..TerminalCaps::default()
    }
}

#[test]
fn cleanup_plan_matches_graphics_protocol() {
    // Kitty：占位符消失即自动清理。
    assert_eq!(
        ViewerCleanup::for_caps(&caps(GraphicsProtocol::Kitty)),
        ViewerCleanup::Automatic
    );
    // Sixel：需要渲染层整片重绘，并给出说明文案。
    let sixel = ViewerCleanup::for_caps(&caps(GraphicsProtocol::Sixel));
    assert_eq!(sixel, ViewerCleanup::Repaint);
    assert_eq!(sixel.status_key(), Some("image-viewer-cleanup-repaint"));
    // ITerm2 保持 disabled / 无协议：从未画过像素层。
    for graphics in [GraphicsProtocol::ITerm2, GraphicsProtocol::None] {
        let plan = ViewerCleanup::for_caps(&caps(graphics));
        assert_eq!(plan, ViewerCleanup::Nothing);
        assert_eq!(plan.status_key(), None);
    }
    assert_eq!(ViewerCleanup::Automatic.status_key(), None);
}

#[test]
fn status_text_keys_cover_degraded_states() {
    assert_eq!(ViewerStatus::Idle.text_key(), None);
    assert_eq!(ViewerStatus::Ready.text_key(), None);
    assert_eq!(
        ViewerStatus::Loading.text_key(),
        Some("image-viewer-status-loading")
    );
    assert_eq!(
        ViewerStatus::Failed.text_key(),
        Some("image-viewer-status-error")
    );
    assert_eq!(
        ViewerStatus::NoProtocol.text_key(),
        Some("image-viewer-status-no-protocol")
    );
    assert_eq!(
        ViewerStatus::TooSmall.text_key(),
        Some("image-viewer-status-too-small")
    );
}

#[test]
fn restore_target_defaults_to_follow_bottom_input_focus() {
    let restore = RestoreTarget::default();
    assert_eq!(restore.follow, ViewerFollow::FollowBottom);
    assert_eq!(restore.anchor, None);
    assert_eq!(restore.focused_entry, None);
    assert!(!restore.input_focus);
}

#[test]
fn viewer_source_maps_to_image_source() {
    let file = ViewerSourceId::File("/tmp/a.png".to_string());
    match file.as_image_source() {
        ImageSource::File(raw) => assert_eq!(raw, "/tmp/a.png"),
        ImageSource::Uploaded(_) => panic!("文件来源不应变成上传"),
    }
    let uploaded = ViewerSourceId::Uploaded(UploadId {
        digest: 7,
        media: UploadMedia::Png,
    });
    match uploaded.as_image_source() {
        ImageSource::Uploaded(id) => {
            assert_eq!(id.digest, 7);
            assert_eq!(id.media, UploadMedia::Png);
        }
        ImageSource::File(_) => panic!("上传来源不应变成文件"),
    }
}
