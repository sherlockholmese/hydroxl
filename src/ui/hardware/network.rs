use crate::app::Workspace;
use crate::backend::Machine;
use crate::operations::Operation;
use crate::theme::Palette;
use crate::ui::primitives::{caption, notice, section, setting as setting_row};
use crate::workflows::{self, DeviceAction, HardwareDraft};
use gpui_kit::assets::IconName as Glyph;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{button::*, *};
use gpui_kit::{Entity, prelude::*, *};

impl Workspace {
    pub(super) fn network(
        &self,
        machine: &Machine,
        d: &HardwareDraft,
        editable: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let new = self.add_device_menu(
            "add-network",
            machine,
            &[DeviceAction::Network, DeviceAction::PortForward],
            &[
                ("Create virtual network…", workflows::virtual_network),
                ("Create host bridge…", workflows::host_bridge),
            ],
            cx,
        );
        let forwards = self.device_rows(machine, &["forward"], cx);
        let mut group = section("Network", Some(new));
        if d.nics.is_empty() {
            return group.child(notice("No network cards", p)).when(!forwards.is_empty(), |g| {
                g.child(crate::ui::primitives::item_list(forwards, p))
            });
        }
        for (i, nic) in d.nics.iter().enumerate() {
            let setting = |label: &'static str, control: AnyElement| setting_row(label, control, p);
            let card_xml = self
                .details
                .devices
                .iter()
                .find(|dev| dev.kind == "network" && dev.target == nic.mac)
                .map(|dev| dev.xml.clone());
            // The card itself reads like a Storage row: which card, its address, and a
            // menu for actions on the card. Its mode is the setting just below, not repeated.
            let title = format!("Network card {}", i + 1);
            let weak = cx.entity().downgrade();
            let busy = self.busy();
            // Cards are found by their saved MAC at click time: a background refresh can
            // change the list between the render that built a control and its click.
            let renew_mac = nic.mac.clone();
            let card_menu = Button::new(("nic-actions", i))
                .ghost()
                .small()
                .icon(Icon::new(Glyph::Ellipsis))
                .accessibility_label(format!("Network card {} actions", i + 1))
                .disabled(!editable)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    let renew = {
                        let weak = weak.clone();
                        let renew_mac = renew_mac.clone();
                        PopupMenuItem::new("New MAC address")
                            .icon(crate::ui::primitives::glyph("refresh-cw"))
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.edit_hardware(
                                        |d| {
                                            if let Some(nic) =
                                                d.nics.iter_mut().find(|n| n.mac == renew_mac)
                                            {
                                                nic.new_mac = crate::operations::random_mac();
                                            }
                                        },
                                        cx,
                                    )
                                });
                            })
                    };
                    let menu = menu.min_w(px(crate::ui::primitives::MENU_MIN_WIDTH)).item(renew);
                    match card_xml.clone() {
                        Some(xml) => {
                            let weak = weak.clone();
                            menu.separator().item(
                                PopupMenuItem::new("Remove card…")
                                    .icon(crate::ui::primitives::glyph("trash"))
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            if let Some(m) = this.selected_machine().cloned() {
                                                this.open_form(
                                                    workflows::confirm(
                                                        "Remove network card",
                                                        "Remove",
                                                        "The guest loses this connection.",
                                                        m,
                                                        Operation::DetachDevice(xml.clone()),
                                                    ),
                                                    window,
                                                    cx,
                                                );
                                            }
                                        });
                                    }),
                            )
                        }
                        None => menu,
                    }
                });
            let card = v_flex()
                .pb_2()
                .child(
                    h_flex()
                        .gap_3()
                        .min_h(px(48.))
                        .child(
                            Icon::new(Glyph::Network).size_4().flex_shrink_0().text_color(p.muted),
                        )
                        .child(
                            v_flex().flex_1().min_w_0().child(title).child(
                                caption(nic.new_mac.clone(), p)
                                    .font_family(cx.theme().mono_font_family.clone()),
                            ),
                        )
                        .child(card_menu),
                )
                .child(setting(
                    "Mode",
                    self.segmented(
                        format!("nic-mode-{i}"),
                        &["Shared", "Virtual network", "Bridged"],
                        match nic.kind.as_str() {
                            "network" => 1,
                            "bridge" => 2,
                            _ => 0,
                        },
                        editable,
                        {
                            let mac = nic.mac.clone();
                            move |d, pick| {
                                if let Some(nic) = d.nics.iter_mut().find(|n| n.mac == mac) {
                                    nic.kind = ["user", "network", "bridge"][pick].into();
                                    nic.source.clear();
                                }
                            }
                        },
                        cx,
                    ),
                ))
                .when(nic.kind != "user", |g| {
                    let options = if nic.kind == "network" {
                        self.details.networks.clone()
                    } else {
                        self.details.bridges.clone()
                    };
                    let mac = nic.mac.clone();
                    g.child(setting(
                        if nic.kind == "network" {
                            "Network"
                        } else {
                            "Bridge"
                        },
                        self.list_menu(
                            ("nic-source", i),
                            options,
                            &nic.source,
                            editable,
                            move |d, v| {
                                if let Some(nic) = d.nics.iter_mut().find(|n| n.mac == mac) {
                                    nic.source = v;
                                }
                            },
                            cx,
                        ),
                    ))
                })
                .child(setting(
                    "Model",
                    self.choice_menu(
                        ("nic-model", i),
                        workflows::NIC_MODELS,
                        &nic.model,
                        editable,
                        {
                            let mac = nic.mac.clone();
                            move |d, v| {
                                if let Some(nic) = d.nics.iter_mut().find(|n| n.mac == mac) {
                                    nic.model = v;
                                }
                            }
                        },
                        cx,
                    ),
                ))
                .child(setting(
                    "Bandwidth",
                    self.bandwidth_control(
                        &machine.id,
                        &nic.mac,
                        nic.bandwidth_in,
                        nic.bandwidth_out,
                        editable,
                        cx,
                    ),
                ))
                .when(nic.kind != "user", |g| {
                    let mac = nic.mac.clone();
                    g.child(setting(
                        "Isolated",
                        self.switch(
                            ("nic-isolated", i),
                            "Isolate from other guests",
                            nic.isolated,
                            editable,
                            move |d, on| {
                                if let Some(nic) = d.nics.iter_mut().find(|n| n.mac == mac) {
                                    nic.isolated = on;
                                }
                            },
                            cx,
                        ),
                    ))
                });
            group = group.child(crate::ui::primitives::item_list(vec![card.into_any_element()], p));
        }
        group.when(!forwards.is_empty(), |g| g.child(crate::ui::primitives::item_list(forwards, p)))
    }

    /// Compact menu over a runtime list, such as host networks or bridges.
    fn list_menu(
        &self,
        id: impl Into<ElementId>,
        options: Vec<String>,
        current: &str,
        enabled: bool,
        apply: impl Fn(&mut HardwareDraft, String) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = Palette::get(cx);
        if options.is_empty() {
            return div().text_color(p.muted).child("None").into_any_element();
        }
        let apply = std::rc::Rc::new(apply);
        let weak = cx.entity().downgrade();
        let current = current.to_owned();
        let shown = if current.is_empty() {
            "Choose".to_owned()
        } else {
            current.clone()
        };
        h_flex()
            .child(
                Button::new(id)
                    .outline()
                    .small()
                    .label(shown)
                    .dropdown_caret(true)
                    .disabled(!enabled)
                    .dropdown_menu(move |mut menu, _, _| {
                        for option in &options {
                            let weak = weak.clone();
                            let apply = apply.clone();
                            let value = option.clone();
                            menu = menu.item(
                                PopupMenuItem::new(option.clone())
                                    .checked(*option == current)
                                    .on_click(move |_, _, cx| {
                                        let value = value.clone();
                                        let apply = apply.clone();
                                        let _ = weak.update(cx, |this, cx| {
                                            this.edit_hardware(|d| apply(d, value), cx)
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .into_any_element()
    }

    /// The card's bandwidth limits, typed in MiB/s; an empty field means unlimited.
    /// The fields are made in the workspace's poll, keyed by machine and MAC.
    fn bandwidth_control(
        &self,
        id: &str,
        mac: &str,
        bandwidth_in: u32,
        bandwidth_out: u32,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = Palette::get(cx);
        let Some((inbound, outbound)) = self.bandwidth_inputs.get(&(id.into(), mac.into())) else {
            return caption("Loading", p).into_any_element();
        };
        // A field disagrees only until the next tick brings it back in step.
        let shown =
            |input: &Entity<InputState>| input.read(cx).value().trim().parse::<u32>().unwrap_or(0);
        if shown(inbound) != bandwidth_in || shown(outbound) != bandwidth_out {
            let summary = if bandwidth_in == 0 && bandwidth_out == 0 {
                "Unlimited".to_owned()
            } else {
                format!("{} in / {} out MiB/s", bandwidth_in, bandwidth_out)
            };
            return caption(summary, p).into_any_element();
        }
        h_flex()
            .gap_4()
            .child(self.bandwidth_field("Bandwidth in (MiB/s)", inbound, editable, cx))
            .child(self.bandwidth_field("Bandwidth out (MiB/s)", outbound, editable, cx))
            .into_any_element()
    }

    /// One typed bandwidth field, in the memory field's shape.
    fn bandwidth_field(
        &self,
        label: &'static str,
        input: &Entity<InputState>,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = Palette::get(cx);
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(caption(label, p))
            .child(
                h_flex()
                    .h(px(32.))
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().input)
                    .overflow_hidden()
                    .child(
                        Input::new(input)
                            .appearance(false)
                            .small()
                            .aria_label(label)
                            .disabled(!enabled),
                    ),
            )
            .into_any_element()
    }
}
