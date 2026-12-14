//! macOS 托盘。NSPopover 不进入菜单跟踪循环，打开期间仍能接收 agent 的速率与倒计时。

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBox, NSBoxType, NSButton, NSButtonType, NSCellImagePosition, NSColor, NSFont, NSImage,
    NSImageScaling, NSImageView, NSLineBreakMode, NSPopover, NSPopoverBehavior, NSTextField,
    NSTitlePosition, NSView, NSViewController,
};
use objc2_foundation::{NSPoint, NSRect, NSRectEdge, NSSize, NSString};
use tokio::sync::mpsc::UnboundedSender;
use tray_icon::TrayIcon;

use super::{TrayAction, TrayModel};
use crate::platform::macos_tray::ButtonTargets;

const WIDTH: f64 = 368.0;
const ACTIONS_HEIGHT: f64 = 88.;
const HEADER_HEIGHT: f64 = 178.;
const HEIGHT: f64 = ACTIONS_HEIGHT + HEADER_HEIGHT;
const INSET: f64 = 16.0;
const INNER: f64 = WIDTH - 2.0 * INSET;
const COLUMN: f64 = (INNER - 12.0) / 2.0;
const RIGHT: f64 = WIDTH - INSET - COLUMN;

pub(super) fn toggle(
    panel: &mut Option<Panel>,
    icon: &TrayIcon,
    model: &TrayModel,
    sender: &UnboundedSender<TrayAction>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::error!("tray panel requested off the main thread");
        return;
    };
    let Some(anchor) = icon.ns_status_item().and_then(|item| item.button(mtm)) else {
        tracing::debug!("tray item removed before panel request");
        return;
    };
    // tray-icon 的 rightMouseDown: 点亮按钮，但只有左键 mouseUp: 会取消高亮。
    anchor.highlight(false);
    if anchor.window().is_none_or(|window| !window.isVisible()) {
        return;
    }
    let panel = panel.get_or_insert_with(|| Panel::new(mtm, sender));
    if panel.popover.isShown() {
        panel.popover.close();
        return;
    }
    panel.update(model, None);
    panel.popover.showRelativeToRect_ofView_preferredEdge(
        anchor.bounds(),
        &anchor,
        NSRectEdge::MinY,
    );
    if let Some(window) = panel.root.window() {
        window.makeKeyWindow();
    }
}

pub(super) struct Panel {
    popover: Retained<NSPopover>,
    root: Retained<NSView>,
    header: Retained<NSView>,
    status: Retained<NSTextField>,
    down: SpeedCard,
    up: SpeedCard,
    disk: Retained<NSTextField>,
    receipt: Retained<NSTextField>,
    show: Retained<NSButton>,
    new_download: Retained<NSButton>,
    pause: Retained<NSButton>,
    resume: Retained<NSButton>,
    game: Retained<NSButton>,
    cancel: Retained<NSButton>,
    settings: Retained<NSButton>,
    restart: Retained<NSButton>,
    quit: Retained<NSButton>,
    _targets: ButtonTargets,
}

impl Panel {
    fn new(mtm: MainThreadMarker, sender: &UnboundedSender<TrayAction>) -> Self {
        let popover = NSPopover::new(mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        let controller = NSViewController::new(mtm);
        let root = NSView::initWithFrame(NSView::alloc(mtm), rect(0., 0., WIDTH, HEIGHT));
        controller.setView(&root);
        popover.setContentViewController(Some(&controller));
        let header = NSView::initWithFrame(
            NSView::alloc(mtm),
            rect(0., ACTIONS_HEIGHT, WIDTH, HEADER_HEIGHT),
        );
        root.addSubview(&header);
        let mut targets = ButtonTargets::default();
        let mut button = |view: &NSView, action, symbol_name: &str, frame| {
            let button = targets.button(&popover, sender, action, "");
            if let Some(image) = symbol(symbol_name) {
                button.setImage(Some(&image));
                button.setImagePosition(NSCellImagePosition::ImageLeading);
            }
            button.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            button.setFrame(frame);
            view.addSubview(&button);
            button
        };
        let name = label(&header, rect(INSET, 143., 155., 21.), 16., true);
        text(&name, "FluxDown");
        let status = label(&header, rect(INSET, 122., 165., 18.), 11., false);
        let show = button(
            &header,
            TrayAction::ShowWindow,
            "arrow.up.right.square",
            rect(184., 125., 132., 32.),
        );
        show.setShowsBorderOnlyWhileMouseInside(true);
        let new_download = button(
            &header,
            TrayAction::NewDownload,
            "plus",
            rect(318., 125., 36., 32.),
        );
        if new_download.image().is_some() {
            new_download.setImagePosition(NSCellImagePosition::ImageOnly);
        } else {
            new_download.setTitle(&NSString::from_str("+"));
        }
        new_download.setBezelColor(Some(&NSColor::systemBlueColor()));
        let down = SpeedCard::new(
            &header,
            INSET,
            "arrow.down.circle.fill",
            &NSColor::systemBlueColor(),
        );
        let up = SpeedCard::new(
            &header,
            RIGHT,
            "arrow.up.circle.fill",
            &NSColor::systemGreenColor(),
        );
        let disk = label(&header, rect(18., 7., 188., 19.), 12., false);
        let game = button(
            &header,
            TrayAction::ToggleGameMode,
            "",
            rect(213., 6., 139., 22.),
        );
        game.setButtonType(NSButtonType::Switch);
        let receipt = label(&root, rect(INSET, ACTIONS_HEIGHT, INNER, 19.), 12., false);
        let cancel = button(
            &root,
            TrayAction::CancelShutdown,
            "timer",
            rect(12., ACTIONS_HEIGHT, INNER + 8., 32.),
        );
        let pause = button(
            &root,
            TrayAction::PauseAll,
            "pause.fill",
            rect(INSET - 4., 51., COLUMN + 8., 32.),
        );
        let resume = button(
            &root,
            TrayAction::ResumeAll,
            "play.fill",
            rect(RIGHT - 4., 51., COLUMN + 8., 32.),
        );
        fill(
            &root,
            rect(INSET, 43., INNER, 1.),
            &NSColor::separatorColor(),
            0.,
        );
        let mut footer = |action, name, x| {
            let control = button(&root, action, name, rect(x, 7., INNER / 3., 30.));
            control.setShowsBorderOnlyWhileMouseInside(true);
            control.setFont(Some(&NSFont::systemFontOfSize(12.)));
            control
        };
        let settings = footer(TrayAction::ShowSettings, "gearshape", INSET);
        let restart = footer(TrayAction::Restart, "arrow.clockwise", INSET + INNER / 3.);
        let quit = footer(TrayAction::Quit, "power", INSET + 2. * INNER / 3.);
        Self {
            popover,
            root,
            header,
            status,
            down,
            up,
            disk,
            receipt,
            show,
            new_download,
            pause,
            resume,
            game,
            cancel,
            settings,
            restart,
            quit,
            _targets: targets,
        }
    }

    pub(super) fn refresh(&self, model: &TrayModel, old: Option<&TrayModel>) {
        if !self.popover.isShown() {
            return;
        }
        if model.visible {
            self.update(model, old);
        } else {
            self.popover.close();
        }
    }

    fn update(&self, model: &TrayModel, old: Option<&TrayModel>) {
        let stats = &model.transfers;
        if old.is_none_or(|m| m.transfers.down != stats.down) {
            text(&self.down.value, &stats.down);
        }
        if old.is_none_or(|m| m.transfers.up != stats.up) {
            text(&self.up.value, &stats.up);
        }
        if old.is_none_or(|m| m.transfers.free != stats.free) {
            text(&self.disk, &stats.free);
        }
        if old.is_none_or(|m| m.downloads_status != model.downloads_status) {
            text(&self.status, &model.downloads_status);
        }
        if old.is_none_or(|m| m.transfers.connected != stats.connected) {
            self.pause.setEnabled(stats.connected);
            self.resume.setEnabled(stats.connected);
        }
        if old.is_none_or(|m| m.game_mode_checked != model.game_mode_checked) {
            self.game.setState(isize::from(model.game_mode_checked));
        }
        if old.is_none_or(|m| {
            m.show_window != model.show_window || m.transfers.down_label != stats.down_label
        }) {
            text(&self.down.caption, &stats.down_label);
            text(&self.up.caption, &stats.up_label);
            self.new_download
                .setToolTip(Some(&NSString::from_str(&model.new_download)));
            for (button, title) in [
                (&self.show, &model.show_window),
                (&self.pause, &model.pause_all),
                (&self.resume, &model.resume_all),
                (&self.game, &model.game_mode),
                (&self.settings, &model.settings),
                (&self.restart, &model.restart),
                (&self.quit, &model.quit),
            ] {
                button_title(button, title);
            }
        }
        if old.is_none_or(|m| m.receipt != model.receipt)
            && let Some(receipt) = &model.receipt
        {
            text(&self.receipt, receipt);
        }
        if old.is_none_or(|m| m.cancel_shutdown != model.cancel_shutdown)
            && let Some(cancel) = &model.cancel_shutdown
        {
            button_title(&self.cancel, cancel);
        }
        if old.is_none_or(|m| {
            m.receipt.is_some() != model.receipt.is_some()
                || m.cancel_shutdown.is_some() != model.cancel_shutdown.is_some()
        }) {
            self.layout(model.receipt.is_some(), model.cancel_shutdown.is_some());
        }
    }

    // AppKit 坐标原点在左下角。可选行只在出现/消失时调整高度，不随读数变化移动按钮。
    fn layout(&self, receipt: bool, cancel: bool) {
        let cancel_height = if cancel { 36. } else { 0. };
        let extra = cancel_height + if receipt { 24. } else { 0. };
        self.cancel.setHidden(!cancel);
        self.receipt.setHidden(!receipt);
        self.receipt
            .setFrameOrigin(NSPoint::new(INSET, ACTIONS_HEIGHT + 2. + cancel_height));
        self.header
            .setFrameOrigin(NSPoint::new(0., ACTIONS_HEIGHT + extra));
        let size = NSSize::new(WIDTH, HEIGHT + extra);
        self.root.setFrameSize(size);
        self.popover.setContentSize(size);
    }
}

struct SpeedCard {
    caption: Retained<NSTextField>,
    value: Retained<NSTextField>,
}

impl SpeedCard {
    fn new(parent: &NSView, x: f64, name: &str, color: &NSColor) -> Self {
        let mtm = MainThreadMarker::from(parent);
        fill(
            parent,
            rect(x, 37., COLUMN, 76.),
            &color.colorWithAlphaComponent(0.11),
            13.,
        );
        let mut start = x + 12.;
        if let Some(image) = symbol(name) {
            let icon =
                NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(start, 84., 17., 17.));
            icon.setImage(Some(&image));
            icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            icon.setContentTintColor(Some(color));
            parent.addSubview(&icon);
            start += 22.;
        }
        let caption = label(
            parent,
            rect(start, 83., x + COLUMN - start - 8., 18.),
            12.,
            false,
        );
        let value = label(parent, rect(x + 11., 48., COLUMN - 20., 29.), 20., true);
        value.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
            20., 0.3,
        )));
        Self { caption, value }
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn fill(parent: &NSView, frame: NSRect, color: &NSColor, radius: f64) {
    let background = NSBox::initWithFrame(NSBox::alloc(MainThreadMarker::from(parent)), frame);
    background.setBoxType(NSBoxType::Custom);
    background.setTitlePosition(NSTitlePosition::NoTitle);
    background.setBorderWidth(0.);
    background.setCornerRadius(radius);
    background.setFillColor(color);
    parent.addSubview(&background);
}

fn label(parent: &NSView, frame: NSRect, size: f64, bold: bool) -> Retained<NSTextField> {
    let field =
        NSTextField::labelWithString(&NSString::from_str(""), MainThreadMarker::from(parent));
    field.setFrame(frame);
    field.setUsesSingleLineMode(true);
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    if bold {
        field.setFont(Some(&NSFont::boldSystemFontOfSize(size)));
    } else {
        field.setFont(Some(&NSFont::systemFontOfSize(size)));
        field.setTextColor(Some(&NSColor::secondaryLabelColor()));
    }
    parent.addSubview(&field);
    field
}

fn text(field: &NSTextField, value: &str) {
    let value = NSString::from_str(value);
    field.setStringValue(&value);
    field.setToolTip(Some(&value));
}

fn button_title(button: &NSButton, title: &str) {
    let title = NSString::from_str(title);
    button.setTitle(&title);
    button.setToolTip(Some(&title));
}

fn symbol(name: &str) -> Option<Retained<NSImage>> {
    if name.is_empty() || !objc2::available!(macos = 11.0) {
        return None;
    }
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)
}
