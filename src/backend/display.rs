//! Resolve and prepare the guest display configuration for the local viewer.
use super::{Connection, virsh};
use anyhow::{Context, Result, bail};

/// Adds a local, socket-only VNC display (plus a USB tablet for absolute pointing) to a
/// stopped machine that lacks one, so Hydroxl can show the guest in its own window.
pub(super) fn ensure_display(connection: Connection, id: &str) -> Result<()> {
    let original = virsh(connection, &["dumpxml", id, "--inactive"])?;
    if roxmltree::Document::parse(&original)?.descendants().any(is_peer_dbus) {
        return Ok(());
    }
    // GPU scanout for a 2D display is only a SPICE delivery choice; drop it when the
    // VNC viewer is chosen, since QEMU cannot serve VNC alongside a SPICE GL context.
    let xml = super::spice::drop_scanout_gl(&original)?.unwrap_or_else(|| original.clone());
    // The VNC viewer has no audio channel: play guest sound on the host directly.
    let xml = match super::spice::host_audio_backend() {
        Some(backend) => super::spice::route_audio(&xml, backend)?.unwrap_or(xml),
        None => xml,
    };
    // Clipboard over VNC: the guest agent talks to QEMU's built-in agent.
    let xml = if super::qemu::supports_vdagent(connection, &xml).unwrap_or(false) {
        super::spice::route_agent(&xml, true)?.unwrap_or(xml)
    } else {
        xml
    };
    let doc = roxmltree::Document::parse(&xml)?;
    let has = |pick: &dyn Fn(roxmltree::Node) -> bool| doc.descendants().any(pick);
    // 3D acceleration requires SPICE GL. Remove stale VNC entries.
    if super::spice::gl_enabled(&doc) {
        return super::spice::prepare(connection, id);
    }
    let vnc = has(&|n| n.has_tag_name("graphics") && n.attribute("type") == Some("vnc"));
    let tablet = has(&|n| n.has_tag_name("input") && n.attribute("type") == Some("tablet"));
    let usb = has(&|n| {
        n.has_tag_name("controller")
            && n.attribute("type") == Some("usb")
            && n.attribute("model") != Some("none")
    });
    // A USB controller set to "none" is deliberate: no controller and no USB tablet are added.
    let usb_disabled = has(&|n| {
        n.has_tag_name("controller")
            && n.attribute("type") == Some("usb")
            && n.attribute("model") == Some("none")
    });
    if vnc && (tablet || usb_disabled) && xml == original {
        return Ok(());
    }
    let mut add = String::new();
    if !vnc {
        add += "<graphics type='vnc' autoport='yes'><listen type='socket'/></graphics>";
    }
    // An absolute tablet keeps the guest pointer exactly under the host pointer.
    if !tablet && !usb_disabled {
        if !usb {
            add += "<controller type='usb' model='qemu-xhci'/>";
        }
        add += "<input type='tablet' bus='usb'/>";
    }
    let devices = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
        .context("The machine configuration is missing its devices section.")?;
    let (range, replacement) = crate::xml::append_child(&xml, devices, &add)?;
    let mut updated = xml;
    updated.replace_range(range, &replacement);
    super::define_xml(connection, &updated)
}

pub(crate) enum DisplayTarget {
    Vnc {
        uri: String,
        clipboard: bool,
    },
    Spice(SpiceOptions),
    Dbus {
        graphics: u32,
        clipboard: bool,
        usb: bool,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct SpiceOptions {
    pub graphics: u32,
    pub clipboard: bool,
    pub usb: bool,
    pub gl: bool,
    pub windows_guest: bool,
}

pub(crate) fn display_target(
    connection: Connection,
    id: &str,
    prefer_spice: bool,
) -> Result<DisplayTarget> {
    // Test hook: point the display at a VNC socket directly, without libvirt.
    if let Some(socket) = std::env::var_os("HYDROXL_VNC_SOCKET") {
        return Ok(DisplayTarget::Vnc {
            uri: format!("vnc+unix://{}", socket.to_string_lossy()),
            clipboard: true,
        });
    }
    let xml = virsh(connection, &["dumpxml", id])?;
    let doc = roxmltree::Document::parse(&xml)?;
    let domain = doc.root_element();
    if domain.attribute("id").is_none() {
        bail!("Waiting for guest display");
    }
    let graphics: Vec<_> = domain
        .children()
        .find(|node| node.has_tag_name("devices"))
        .into_iter()
        .flat_map(|devices| devices.children().filter(|node| node.has_tag_name("graphics")))
        .collect();
    let spice = graphics.iter().position(|node| node.attribute("type") == Some("spice"));
    let vnc = graphics.iter().any(|node| node.attribute("type") == Some("vnc"));
    if let Some(index) = graphics.iter().copied().position(is_peer_dbus) {
        let clipboard = super::spice::peer_clipboard(&doc);
        let usb = domain.descendants().any(|node| {
            node.has_tag_name("controller")
                && node.attribute("type") == Some("usb")
                && node.attribute("model") != Some("none")
        });
        return Ok(DisplayTarget::Dbus {
            graphics: index as u32,
            clipboard,
            usb,
        });
    }
    if let Some(index) = spice {
        let gl = super::spice::gl_enabled(&doc);
        if gl || prefer_spice || !vnc {
            let clipboard = !graphics[index].children().any(|node| {
                node.has_tag_name("clipboard") && node.attribute("copypaste") == Some("no")
            });
            let usb = domain.descendants().any(|node| {
                node.has_tag_name("redirdev") && node.attribute("type") == Some("spicevmc")
            });
            return Ok(DisplayTarget::Spice(SpiceOptions {
                graphics: index as u32,
                clipboard,
                usb,
                gl,
                windows_guest: windows_guest(domain),
            }));
        }
    }
    if vnc {
        let endpoint = virsh(connection, &["domdisplay", "--type", "vnc", id])?;
        if !endpoint.trim().is_empty() {
            let clipboard = !doc.descendants().any(|node| {
                node.has_tag_name("clipboard") && node.attribute("copypaste") == Some("no")
            });
            return Ok(DisplayTarget::Vnc {
                uri: endpoint,
                clipboard,
            });
        }
    }
    bail!("The guest has no SPICE, VNC, or peer D-Bus display.")
}

fn windows_guest(domain: roxmltree::Node<'_, '_>) -> bool {
    let os = domain
        .descendants()
        .find(|node| node.has_tag_name(("http://libosinfo.org/xmlns/libvirt/domain/1.0", "os")))
        .and_then(|node| node.attribute("id"));
    if let Some(os) = os.filter(|os| !os.is_empty()) {
        return os.to_ascii_lowercase().contains("microsoft.com/win/");
    }
    domain
        .children()
        .find(|node| node.has_tag_name("name"))
        .and_then(|node| node.text())
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name.contains("windows")
                || name
                    .strip_prefix("win")
                    .is_some_and(|suffix| suffix.starts_with(|c: char| c.is_ascii_digit()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_cursor_path_prefers_os_metadata() {
        let detected = |name: &str, os: &str| {
            let xml = format!(
                "<domain><name>{name}</name><metadata><info:libosinfo xmlns:info='http://libosinfo.org/xmlns/libvirt/domain/1.0'><info:os id='{os}'/></info:libosinfo></metadata></domain>"
            );
            windows_guest(roxmltree::Document::parse(&xml).unwrap().root_element())
        };
        assert!(detected("Work VM", "http://microsoft.com/win/11"));
        assert!(detected("Windows 11 Demo", ""));
        assert!(!detected("Windows Migration", "http://ubuntu.com/ubuntu/24.04"));
        assert!(!detected("Debian", ""));
        assert!(!detected("Winter", ""));
    }
}

pub(crate) fn is_peer_dbus(node: roxmltree::Node<'_, '_>) -> bool {
    node.has_tag_name("graphics")
        && node.attribute("type") == Some("dbus")
        && node.attribute("p2p") == Some("yes")
}

/// Hot-plugs a USB tablet into a running guest that has a USB controller but no tablet.
pub fn ensure_live_tablet(connection: Connection, id: &str) -> Result<()> {
    let xml = virsh(connection, &["dumpxml", id])?;
    let doc = roxmltree::Document::parse(&xml)?;
    let tablet =
        doc.descendants().any(|n| n.has_tag_name("input") && n.attribute("type") == Some("tablet"));
    let usb = doc.descendants().any(|n| {
        n.has_tag_name("controller")
            && n.attribute("type") == Some("usb")
            && n.attribute("model") != Some("none")
    });
    if tablet || !usb {
        return Ok(());
    }
    let file = crate::xml::temporary("<input type='tablet' bus='usb'/>")?;
    let path = crate::files::path_text(file.path())?;
    let info = virsh(connection, &["dominfo", id])?;
    let persistent = info.lines().any(|line| {
        line.starts_with("Persistent:") && line.split_whitespace().last() == Some("yes")
    });
    let mut args = vec!["attach-device", id, path, "--live"];
    if persistent {
        args.push("--config");
    }
    virsh(connection, &args).map(|_| ())
}
