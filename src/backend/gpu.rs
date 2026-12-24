//! Discover 3D VirtIO GPU properties on the emulator used to start a domain.
use super::{Connection, virsh};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuFeatures {
    pub venus: bool,
    pub neptune: bool,
    pub refresh_rate: bool,
}

pub(crate) const QEMU_NS: &str = "http://libvirt.org/schemas/domain/qemu/1.0";
/// libvirt's alias for the first video device, which carries the 3D renderer.
pub(crate) const VIDEO_ALIAS: &str = "video0";

/// Size of the window guest blob resources are mapped through, as UTM sets it.
pub const HOSTMEM_BYTES: u64 = 8 << 30;

pub const NEPTUNE_HOST_MISSING: &str = "Select a Neptune-enabled QEMU build in Overview.";
pub const TRITON_ARCH_UNSUPPORTED: &str =
    "Triton is available for x86-64 and ARM64 Windows guests.";

pub fn triton_arch(arch: &str) -> bool {
    matches!(arch, "x86_64" | "aarch64")
}

fn device(arch: &str) -> &'static str {
    if matches!(arch, "x86_64" | "i686") {
        "virtio-vga-gl"
    } else {
        "virtio-gpu-gl-pci"
    }
}

pub(crate) fn parse(help: &str) -> GpuFeatures {
    let has =
        |name: &str| help.lines().any(|line| line.trim_start().starts_with(&format!("{name}=")));
    GpuFeatures {
        venus: has("venus"),
        neptune: has("neptune"),
        refresh_rate: has("refresh_rate"),
    }
}

/// Give a 3D guest the host display's refresh rate, which SPICE and D-Bus cannot report.
pub(super) fn prepare_refresh_rate(
    connection: Connection,
    id: &str,
    millihertz: Option<u32>,
) -> Result<()> {
    let xml = virsh(connection, &["dumpxml", id, "--inactive"])?;
    let doc = roxmltree::Document::parse(&xml)?;
    let root = doc.root_element();
    if video_properties(root).is_none() {
        return Ok(());
    }
    let arch = super::qemu::domain_arch(root).unwrap_or("x86_64");
    let supported = gpu_features(arch, super::qemu::domain_emulator(root)).refresh_rate;
    match with_refresh_rate(&xml, millihertz, supported)? {
        Some(updated) => super::define_xml(connection, &updated),
        None => Ok(()),
    }
}

/// The frontend properties Hydroxl sets on the primary video device of a 3D machine.
fn video_properties<'a, 'input>(
    root: roxmltree::Node<'a, 'input>,
) -> Option<roxmltree::Node<'a, 'input>> {
    let child = |node: roxmltree::Node<'a, 'input>, name: &str, alias: Option<&str>| {
        node.children().find(|n| {
            n.has_tag_name((QEMU_NS, name)) && (alias.is_none() || n.attribute("alias") == alias)
        })
    };
    let device = child(child(root, "override", None)?, "device", Some(VIDEO_ALIAS))?;
    child(device, "frontend", None).filter(|node| node.has_children())
}

/// Returns the edited domain, or `None` when it is already correct. An unknown rate keeps
/// the last one, and an emulator without the property must not receive it.
fn with_refresh_rate(
    xml: &str,
    millihertz: Option<u32>,
    supported: bool,
) -> Result<Option<String>> {
    let doc = roxmltree::Document::parse(xml)?;
    let Some(frontend) = video_properties(doc.root_element()) else {
        return Ok(None);
    };
    let current = frontend.children().find(|n| {
        n.has_tag_name((QEMU_NS, "property")) && n.attribute("name") == Some("refresh_rate")
    });
    let mut updated = xml.to_owned();
    match (current, millihertz.filter(|_| supported)) {
        (Some(node), _) if !supported => updated.replace_range(node.range(), ""),
        (Some(node), Some(rate)) => {
            let value = node.attribute_node("value").context("Invalid refresh rate property.")?;
            if value.value() == rate.to_string() {
                return Ok(None);
            }
            updated.replace_range(value.range_value(), &rate.to_string());
        }
        (None, Some(rate)) => {
            let first = frontend.first_element_child().context("Invalid video properties.")?;
            let prefix = doc.root_element().lookup_prefix(QEMU_NS).unwrap_or("qemu");
            updated.insert_str(
                first.range().start,
                &format!("<{prefix}:property name='refresh_rate' type='unsigned' value='{rate}'/>"),
            );
        }
        (_, None) => return Ok(None),
    }
    Ok(Some(updated))
}

pub fn gpu_features(arch: &str, emulator: Option<&str>) -> GpuFeatures {
    super::qemu::probe_emulator(arch, emulator)
        .map_or_else(GpuFeatures::default, |path| probe(&path, arch))
}

fn probe(path: &Path, arch: &str) -> GpuFeatures {
    type CacheKey = (PathBuf, SystemTime, &'static str);
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, GpuFeatures>>> = OnceLock::new();
    let Some(key) = path.canonicalize().ok().and_then(|path| {
        Some((path.clone(), path.metadata().ok()?.modified().ok()?, device(arch)))
    }) else {
        return GpuFeatures::default();
    };
    let cache = CACHE.get_or_init(Default::default);
    if let Some(features) = cache.lock().ok().and_then(|c| c.get(&key).copied()) {
        return features;
    }
    let Ok(help) = crate::files::path_text(path)
        .and_then(|path| super::run(path, &["-device", &format!("{},help", device(arch))]))
    else {
        return GpuFeatures::default();
    };
    let features = parse(&help);
    if let Ok(mut cache) = cache.lock() {
        cache.insert(key, features);
    }
    features
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_properties_from_device_help() {
        let help = "virtio-vga-gl options:\n  blob=<bool>            - on/off (default: off)\n  \
                    venus=<bool>           - on/off (default: off)\n  hostmem=<size>\n";
        assert_eq!(
            parse(help),
            GpuFeatures {
                venus: true,
                neptune: false,
                refresh_rate: false
            }
        );
        let help = format!(
            "{help}  neptune=<bool>         - on/off (default: off)\n  \
                            refresh_rate=<uint32>  - (default: 0)\n"
        );
        assert_eq!(
            parse(&help),
            GpuFeatures {
                venus: true,
                neptune: true,
                refresh_rate: true
            }
        );
        assert_eq!(parse("  context_init=<bool>\n"), GpuFeatures::default());
    }

    #[test]
    fn the_refresh_rate_follows_the_host_display_and_emulator() -> Result<()> {
        let xml = format!(
            "<domain xmlns:qemu='{QEMU_NS}'><devices/><qemu:override>\
             <qemu:device alias='net0'><qemu:frontend>\
             <qemu:property name='refresh_rate' type='unsigned' value='1'/>\
             </qemu:frontend></qemu:device>\
             <qemu:device alias='video0'><qemu:frontend>\
             <qemu:property name='neptune' type='bool' value='true'/>\
             </qemu:frontend></qemu:device></qemu:override></domain>"
        );
        let video_rate = |xml: &str| -> Result<Option<String>> {
            let doc = roxmltree::Document::parse(xml)?;
            let properties = video_properties(doc.root_element()).context("no properties")?;
            assert!(properties.children().any(|n| n.attribute("name") == Some("neptune")));
            assert!(xml.contains("value='1'"));
            Ok(properties
                .children()
                .find(|n| n.attribute("name") == Some("refresh_rate"))
                .and_then(|n| n.attribute("value"))
                .map(str::to_owned))
        };
        let sixty = with_refresh_rate(&xml, Some(59_940), true)?.context("unchanged")?;
        assert_eq!(video_rate(&sixty)?.as_deref(), Some("59940"));
        assert_eq!(with_refresh_rate(&sixty, Some(59_940), true)?, None);
        // The display is not always known, for example under X11.
        assert_eq!(with_refresh_rate(&sixty, None, true)?, None);
        let faster = with_refresh_rate(&sixty, Some(120_000), true)?.context("unchanged")?;
        assert_eq!(video_rate(&faster)?.as_deref(), Some("120000"));
        // QEMU refuses to start with a property it does not know.
        let stock = with_refresh_rate(&faster, Some(120_000), false)?.context("unchanged")?;
        assert_eq!(video_rate(&stock)?, None);
        assert_eq!(with_refresh_rate(&stock, Some(120_000), false)?, None);
        assert_eq!(with_refresh_rate("<domain><devices/></domain>", Some(60_000), true)?, None);
        Ok(())
    }
}
