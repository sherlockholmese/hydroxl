use super::primitives::caption;
use crate::app::{Job, Workspace};
use crate::backend::Machine;
use crate::forms::FormSpec;
use crate::operations::{Device, Operation};
use crate::theme::{BODY_SIZE, Palette};
use crate::workflows::{self, DeviceAction};
use gpui_kit::assets::IconName as Glyph;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{button::*, *};
use gpui_kit::{prelude::*, *};

/// What a device row's menu can do. Forms open a dialog; direct operations run at once.
#[derive(Clone)]
enum RowAction {
    Form(fn(&Machine, &Device) -> FormSpec),
    Direct(fn(&Device) -> Operation),
}

fn row_actions(device: &Device) -> Vec<(&'static str, RowAction, bool)> {
    // (label, action, requires powered-off machine)
    match device.kind.as_str() {
        "cdrom" => vec![
            ("Mount ISO", RowAction::Form(|m, d| workflows::mount(m, d.target.clone())), false),
            (
                "Mount guest tools",
                RowAction::Form(|m, d| workflows::guest_tools(m, Some(d.target.clone()))),
                false,
            ),
            ("Eject", RowAction::Direct(|d| Operation::EjectIso(d.target.clone())), false),
            ("Edit drive", RowAction::Form(workflows::edit_drive), true),
        ],
        "disk" => vec![
            ("Edit drive", RowAction::Form(workflows::edit_drive), true),
            ("Resize", RowAction::Form(|m, d| workflows::resize(m, d.target.clone())), true),
            ("Compact", RowAction::Form(|m, d| workflows::compact(m, d.target.clone())), true),
            (
                "Detach",
                RowAction::Form(|m, d| {
                    workflows::confirm(
                        "Detach disk",
                        "Detach",
                        "The disk file is kept.",
                        m.clone(),
                        Operation::DetachDisk(d.target.clone()),
                    )
                }),
                true,
            ),
        ],
        kind => {
            let remove: fn(&Machine, &Device) -> FormSpec = if kind == "forward" {
                |m, d| {
                    workflows::confirm(
                        "Remove port forward",
                        "Remove",
                        "The rule is removed at the next start.",
                        m.clone(),
                        Operation::RemovePortForward(d.xml.clone()),
                    )
                }
            } else {
                |m, d| {
                    workflows::confirm(
                        "Remove device",
                        "Remove",
                        "The device is disconnected at the next start.",
                        m.clone(),
                        Operation::DetachDevice(d.xml.clone()),
                    )
                }
            };
            vec![("Remove", RowAction::Form(remove), true)]
        }
    }
}

fn glyph(kind: &str) -> Glyph {
    match kind {
        "cdrom" => Glyph::Disc3,
        "network" | "forward" => Glyph::Network,
        "usb" => Glyph::Usb,
        _ => Glyph::HardDrive,
    }
}

type ExtraDeviceForm = (&'static str, fn() -> FormSpec);

impl Workspace {
    /// "Add" menu for one hardware section. Each entry opens its focused form.
    pub(crate) fn add_device_menu(
        &self,
        id: &'static str,
        machine: &Machine,
        actions: &'static [DeviceAction],
        extra: &'static [ExtraDeviceForm],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak = cx.entity().downgrade();
        let busy = self.busy();
        let editable = machine.can_edit();
        let m = machine.clone();
        Button::new(id)
            .ghost()
            .small()
            .label("Add")
            .icon(Icon::new(Glyph::Plus))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                menu = menu.min_w(px(super::primitives::MENU_MIN_WIDTH));
                for &action in actions {
                    let weak = weak.clone();
                    let m = m.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{}…", action.label()))
                            .icon(super::primitives::glyph(action.icon()))
                            .disabled(busy || (action.requires_power_off() && !editable))
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    if let Some(form) = workflows::device_form(
                                        action,
                                        &m,
                                        this.preferences.connection,
                                    ) {
                                        this.open_form(form, window, cx);
                                    }
                                });
                            }),
                    );
                }
                if !extra.is_empty() {
                    menu = menu.separator();
                }
                for &(label, form) in extra {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(label).disabled(busy).on_click(
                        move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| this.open_form(form(), window, cx));
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    /// Ledger rows for the devices a section owns, each with its own action menu.
    pub(crate) fn device_rows(
        &self,
        machine: &Machine,
        kinds: &[&str],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let p = Palette::get(cx);
        let busy = self.busy();
        let editable = machine.can_edit();
        let weak = cx.entity().downgrade();
        let shown: Vec<&Device> =
            self.details.devices.iter().filter(|d| kinds.contains(&d.kind.as_str())).collect();
        // Rows that show the same file name need their folders to tell them apart.
        let names: Vec<&str> = shown.iter().map(|device| row_name(&device.source)).collect();
        let mut rows = Vec::new();
        for (index, device) in shown.iter().copied().enumerate() {
            let d = device.clone();
            let m = machine.clone();
            let weak = weak.clone();
            let size = self
                .details
                .disk_sizes
                .iter()
                .find(|(target, ..)| *target == device.target && device.kind == "disk")
                .map(|(_, capacity, used)| disk_usage(*used, *capacity));
            let menu = Button::new((SharedString::from(format!("device-{}", kinds[0])), index))
                .ghost()
                .small()
                .icon(Icon::new(Glyph::Ellipsis))
                .accessibility_label(format!("{} {} actions", d.label, d.target))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    for (label, action, needs_off) in row_actions(&d) {
                        let disabled = busy
                            || (needs_off && !editable)
                            || (label == "Eject" && d.source == "Empty");
                        // An entry that opens a dialog says so, the same way in every menu.
                        let label = match action {
                            RowAction::Form(_) => format!("{label}…"),
                            RowAction::Direct(_) => label.to_owned(),
                        };
                        let weak = weak.clone();
                        let m = m.clone();
                        let d = d.clone();
                        menu = menu.item(PopupMenuItem::new(label).disabled(disabled).on_click(
                            move |_, window, cx| {
                                let _ = weak.update(cx, |this, cx| match &action {
                                    RowAction::Form(form) => {
                                        this.open_form(form(&m, &d), window, cx)
                                    }
                                    RowAction::Direct(op) => {
                                        this.begin(Job::Operation(m.clone(), op(&d)), None, cx);
                                    }
                                });
                            },
                        ));
                    }
                    menu
                });
            let source = if device.source.contains('/') {
                std::path::Path::new(&device.source)
                    .file_name()
                    .map_or(device.source.clone(), |n| n.to_string_lossy().into_owned())
            } else {
                device.source.clone()
            };
            // The caption names the row: label and target, the format a disk carries,
            // then the folder when this list shows the same file name twice.
            let repeated = names.iter().filter(|name| name == &&names[index]).count() > 1;
            let mut caption_text = if device.target.is_empty() {
                device.label.clone()
            } else {
                format!("{} {}", device.label, device.target)
            };
            if device.kind == "disk"
                && let Some(format) = device.format.as_deref()
            {
                caption_text = format!("{caption_text} · {format}");
            }
            if repeated && let Some(folder) = folder_name(&device.source) {
                caption_text = format!("{caption_text} · {folder}");
            }
            rows.push(
                h_flex()
                    .gap_3()
                    .min_h(px(48.))
                    .child(
                        Icon::new(glyph(&device.kind)).size_4().flex_shrink_0().text_color(p.muted),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .text_size(px(BODY_SIZE))
                                    .child(div().truncate().child(source))
                                    .when_some(size, |row, size| {
                                        row.child(
                                            div().flex_shrink_0().text_color(p.muted).child(size),
                                        )
                                    }),
                            )
                            .child(caption(caption_text, p).truncate()),
                    )
                    .child(menu)
                    .into_any_element(),
            );
        }
        rows
    }
}

fn gib(bytes: u64) -> String {
    let gib = bytes as f64 / (1u64 << 30) as f64;
    if gib.fract() < 0.05 {
        format!("{gib:.0}")
    } else {
        format!("{gib:.1}")
    }
}

/// Disk usage, worded the same wherever it appears.
pub(crate) fn disk_usage(used: u64, capacity: u64) -> String {
    format!("{} of {}", human_bytes(used), human_bytes(capacity))
}

/// Bytes as a short size, in GB above 1 GB and MB below.
pub(crate) fn human_bytes(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{} GiB", gib(bytes))
    } else {
        format!("{} MiB", bytes >> 20)
    }
}

/// The name a device row shows for its source: the file name, or the whole value.
fn row_name(source: &str) -> &str {
    std::path::Path::new(source).file_name().and_then(|name| name.to_str()).unwrap_or(source)
}

/// The folder a source sits in, for telling same-named files apart.
fn folder_name(source: &str) -> Option<&str> {
    std::path::Path::new(source)
        .parent()
        .and_then(std::path::Path::file_name)
        .and_then(std::ffi::OsStr::to_str)
}

#[cfg(test)]
mod tests {
    use super::{folder_name, row_name};

    #[test]
    fn a_row_shows_the_file_name_and_the_folder_it_sits_in() {
        assert_eq!(row_name("/home/user/win11/disk.qcow2"), "disk.qcow2");
        assert_eq!(row_name("disk.qcow2"), "disk.qcow2");
        // Sources that are not paths stay whole, like an empty drive's "Empty".
        assert_eq!(row_name("Empty"), "Empty");
        assert_eq!(row_name(""), "");
        assert_eq!(folder_name("/home/user/win11/disk.qcow2"), Some("win11"));
        // No folder to name: nothing to disambiguate with.
        assert_eq!(folder_name("disk.qcow2"), None);
        assert_eq!(folder_name("Empty"), None);
    }
}
