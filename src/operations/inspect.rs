use super::capture::preview;
use super::snapshots::snapshot_labels;
use super::{Details, Device, Snapshot};
use crate::backend::{self, Connection, State};
use anyhow::{Context, Result};
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Disks and CD/DVD drives, with the image format each drive is configured for.
fn disk_devices(xml: &str, doc: &roxmltree::Document) -> Vec<Device> {
    doc.descendants()
        .filter(|n| n.has_tag_name("disk"))
        .map(|n| {
            let kind = n.attribute("device").unwrap_or("disk");
            let target = n
                .children()
                .find(|c| c.has_tag_name("target"))
                .and_then(|c| c.attribute("dev"))
                .unwrap_or("");
            let source = n
                .children()
                .find(|c| c.has_tag_name("source"))
                .and_then(|c| c.attribute("file").or_else(|| c.attribute("dev")))
                .unwrap_or("Empty");
            let format = n
                .children()
                .find(|c| c.has_tag_name("driver"))
                .and_then(|c| c.attribute("type"))
                .map(str::to_owned);
            Device {
                label: if kind == "cdrom" {
                    "CD/DVD"
                } else {
                    "Disk"
                }
                .into(),
                kind: kind.into(),
                target: target.into(),
                source: source.into(),
                format,
                xml: xml[n.range()].to_owned(),
            }
        })
        .collect()
}

/// One preview file per machine, overwritten by each capture, so refreshes never
/// litter the temporary folder.
fn preview_path(id: &str) -> PathBuf {
    let clean: String = id.chars().filter(|c| c.is_ascii_hexdigit() || *c == '-').collect();
    std::env::temp_dir().join(format!("hydroxl-preview-{}-{clean}.png", std::process::id()))
}

/// How long a captured preview serves before the next refresh takes a new one.
const PREVIEW_SECONDS: u64 = 30;

/// Reuses the preview while it is recent, so a details view that refreshes every few
/// seconds does not pay for a full-screen screendump on each pass. A preview that
/// vanished before this check is simply captured again.
fn preview_fresh(path: &Path) -> bool {
    std::fs::metadata(path).and_then(|metadata| metadata.modified()).ok().is_some_and(fresh)
}

/// A capture from the last 30 seconds is recent enough; one stamped in the future is
/// clock skew, not a stale preview.
fn fresh(captured: SystemTime) -> bool {
    captured.elapsed().map_or(true, |age| age <= Duration::from_secs(PREVIEW_SECONDS))
}

pub fn details(c: Connection, id: &str) -> Result<Details> {
    let xml = backend::virsh(c, &["dumpxml", id])?;
    let doc = roxmltree::Document::parse(&xml)
        .context("Could not read the machine configuration XML.")?;
    let mut devices = disk_devices(&xml, &doc);
    for n in doc.descendants().filter(|n| n.has_tag_name("filesystem")) {
        let tag = n
            .children()
            .find(|c| c.has_tag_name("target"))
            .and_then(|c| c.attribute("dir"))
            .unwrap_or("share");
        let source = n
            .children()
            .find(|c| c.has_tag_name("source"))
            .and_then(|c| c.attribute("dir"))
            .unwrap_or("");
        devices.push(Device {
            label: "Shared folder".into(),
            kind: "share".into(),
            format: None,
            target: tag.into(),
            source: source.into(),
            xml: xml[n.range()].to_owned(),
        });
    }
    for n in doc.descendants().filter(|n| n.has_tag_name("interface")) {
        let mac = n
            .children()
            .find(|n| n.has_tag_name("mac"))
            .and_then(|n| n.attribute("address"))
            .unwrap_or("Network");
        let source = n
            .children()
            .find(|n| n.has_tag_name("source"))
            .and_then(|n| n.attribute("network").or_else(|| n.attribute("bridge")))
            .unwrap_or("Shared network");
        devices.push(Device {
            label: "Network".into(),
            kind: "network".into(),
            format: None,
            target: mac.into(),
            source: source.to_owned(),
            xml: xml[n.range()].to_owned(),
        });
    }
    for n in doc
        .descendants()
        .filter(|n| n.has_tag_name("hostdev") && n.attribute("type") == Some("usb"))
    {
        let address = n.descendants().find(|n| n.has_tag_name("address"));
        let bus = address.and_then(|n| n.attribute("bus")).unwrap_or("?");
        let device = address.and_then(|n| n.attribute("device")).unwrap_or("?");
        devices.push(Device {
            label: "USB".into(),
            kind: "usb".into(),
            format: None,
            target: format!("Bus {bus}"),
            source: format!("Device {device}"),
            xml: xml[n.range()].to_owned(),
        });
    }

    for node in doc.descendants().filter(|n| n.has_tag_name("portForward")) {
        let protocol = node.attribute("proto").unwrap_or("tcp").to_uppercase();
        let host = node.attribute("address").unwrap_or("Any address");
        let ports = node.children().find(|n| n.has_tag_name("range"));
        let start = ports.and_then(|n| n.attribute("start")).unwrap_or("all");
        let guest = ports.and_then(|n| n.attribute("to")).unwrap_or(start);
        devices.push(Device {
            label: "Port forward".into(),
            kind: "forward".into(),
            format: None,
            target: format!("{protocol} {host}:{start}"),
            source: format!("Guest port {guest}"),
            xml: xml[node.range()].into(),
        });
    }
    let mut snapshot_error = None;
    let labels = snapshot_labels(id).unwrap_or_else(|error| {
        eprintln!("Could not load snapshot names for {id}: {error:#}");
        snapshot_error =
            Some("Custom snapshot names could not be loaded. The original names are shown.".into());
        Default::default()
    });
    let snapshot_names =
        backend::virsh(c, &["snapshot-list", id, "--name"]).unwrap_or_else(|error| {
            eprintln!("Could not list snapshots for {id}: {error:#}");
            snapshot_error = Some("Could not load snapshots.".into());
            String::new()
        });
    let mut snapshots = Vec::new();
    for name in snapshot_names.lines().filter(|s| !s.is_empty()) {
        let snapshot_xml = match backend::virsh(c, &["snapshot-dumpxml", id, name]) {
            Ok(xml) => xml,
            Err(error) if error.is::<backend::SnapshotNotFound>() => continue,
            Err(error) => {
                eprintln!("Could not read snapshot {name}: {error:#}");
                snapshot_error = Some("Some snapshots could not be loaded.".into());
                continue;
            }
        };
        let doc = match roxmltree::Document::parse(&snapshot_xml) {
            Ok(doc) => doc,
            Err(error) => {
                eprintln!("Could not parse snapshot {name}: {error}");
                snapshot_error = Some("Some snapshots could not be loaded.".into());
                continue;
            }
        };
        let state = doc
            .descendants()
            .find(|n| n.has_tag_name("state"))
            .and_then(|n| n.text())
            .unwrap_or("unknown");
        let parent = doc
            .descendants()
            .find(|n| n.has_tag_name("parent"))
            .and_then(|n| n.children().find(|c| c.has_tag_name("name")))
            .and_then(|n| n.text())
            .map(str::to_owned);
        let parent = parent.map(|parent| labels.get(&parent).cloned().unwrap_or(parent));
        snapshots.push(Snapshot {
            name: name.into(),
            label: labels.get(name).cloned().unwrap_or_else(|| name.into()),
            state: snapshot_state_label(state).into(),
            parent,
        });
    }
    let running = backend::virsh(c, &["domstate", id])
        .is_ok_and(|state| State::from_virsh(&state) == State::Running);
    let disk_sizes = devices
        .iter()
        .filter(|d| d.kind == "disk" && !d.target.is_empty())
        .filter_map(|d| {
            let info = backend::virsh(c, &["domblkinfo", id, &d.target]).ok()?;
            let field = |name: &str| {
                info.lines()
                    .find_map(|l| l.strip_prefix(name))
                    .and_then(|v| v.trim().parse::<u64>().ok())
            };
            Some((
                d.target.clone(),
                field("Capacity:")?,
                field("Physical:").or(field("Allocation:"))?,
            ))
        })
        .collect();
    let agent = has_agent_channel(&xml);
    let leases = doc
        .descendants()
        .any(|n| n.has_tag_name("interface") && n.attribute("type") == Some("network"));
    let addresses = if running {
        guest_addresses(c, id, agent, leases)
    } else {
        Vec::new()
    };
    let mut graphics = doc.descendants().filter(|node| node.has_tag_name("graphics"));
    let can_screendump = graphics.clone().next().is_some()
        && !graphics.any(|node| {
            node.attribute("type") == Some("dbus")
                || node.children().any(|child| {
                    child.has_tag_name("gl") && child.attribute("enable") == Some("yes")
                })
        });
    let preview = if running && can_screendump {
        // The fixed name reuses a recent capture; an error just falls back to
        // showing no preview until the next refresh.
        let path = preview_path(id);
        if preview_fresh(&path) || preview(c, id, &path).is_ok() {
            Some(path)
        } else {
            None
        }
    } else {
        None
    };
    let neptune_ready = backend::qemu::domain_arch(doc.root_element())
        .filter(|arch| backend::triton_arch(arch))
        .is_some_and(|arch| {
            backend::gpu_features(arch, backend::qemu::domain_emulator(doc.root_element())).neptune
        });
    Ok(Details {
        neptune_ready,
        snapshots,
        devices,
        xml,
        snapshot_error,
        preview,
        networks: backend::virsh(c, &["net-list", "--all", "--name"])
            .map(|s| s.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
            .unwrap_or_default(),
        bridges: host_bridges(),
        disk_sizes,
        addresses,
    })
}

fn snapshot_state_label(state: &str) -> &'static str {
    match state.trim() {
        "shutoff" => State::Stopped.label(),
        "disk-snapshot" => "Disk only",
        "blocked" => "Blocked",
        "shutdown" => "Shutting down",
        _ => State::from_virsh(state).label(),
    }
}

/// Whether the domain has the QEMU guest agent's virtio channel.
pub fn has_agent_channel(xml: &str) -> bool {
    xml.contains("org.qemu.guest_agent.0")
}

/// IPv4 addresses from the guest agent, then from libvirt's DHCP leases. Each source is
/// asked only when the domain is configured for it, so a refresh never logs failures.
fn guest_addresses(c: Connection, id: &str, agent: bool, leases: bool) -> Vec<String> {
    let sources = [("agent", agent), ("lease", leases)];
    for source in sources.into_iter().filter(|(_, on)| *on).map(|(s, _)| s) {
        let Ok(out) = backend::virsh(c, &["domifaddr", id, "--source", source]) else {
            continue;
        };
        let found: Vec<String> = out
            .lines()
            .filter_map(|line| {
                let cols: Vec<&str> = line.split_whitespace().collect();
                let at = cols.iter().position(|c| *c == "ipv4")?;
                let address = cols.get(at + 1)?.split('/').next()?;
                (!address.starts_with("127.")).then(|| address.to_owned())
            })
            .collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// Host bridge interfaces, from sysfs.
fn host_bridges() -> Vec<String> {
    let mut bridges: Vec<String> = std::fs::read_dir("/sys/class/net")
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().join("bridge").is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    bridges.sort();
    bridges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_libvirt_snapshot_states() {
        assert_eq!(snapshot_state_label("shutoff"), "Powered off");
        assert_eq!(snapshot_state_label("disk-snapshot"), "Disk only");
        assert_eq!(snapshot_state_label("running"), "Running");
    }

    #[test]
    fn disk_devices_carry_the_configured_format() -> Result<()> {
        let xml = "<domain><devices>\
            <disk type='file' device='disk'><driver name='qemu' type='qcow2'/>\
            <source file='/d.qcow2'/><target dev='vda'/></disk>\
            <disk type='file' device='cdrom'><driver type='raw'/>\
            <source file='/i.iso'/><target dev='sda'/></disk>\
            <disk type='file' device='disk'><source file='/n.qcow2'/><target dev='vdb'/></disk>\
            </devices></domain>";
        let devices = disk_devices(xml, &roxmltree::Document::parse(xml)?);
        assert_eq!(devices[0].target, "vda");
        assert_eq!(devices[0].format.as_deref(), Some("qcow2"));
        assert_eq!(devices[1].label, "CD/DVD");
        assert_eq!(devices[1].format.as_deref(), Some("raw"));
        assert_eq!(devices[2].format, None);
        Ok(())
    }

    #[test]
    fn names_one_preview_file_per_machine() {
        let name =
            preview_path("0f7e-E7b1 90x/").file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("hydroxl-preview-"), "{name}");
        assert!(name.ends_with("-0f7e-E7b190.png"), "{name}");
    }

    #[test]
    fn reuses_only_a_recent_preview() {
        let now = SystemTime::now();
        assert!(fresh(now));
        // Well inside the window; the exact boundary drifts past 30 s while the test runs.
        assert!(fresh(now - Duration::from_secs(29)));
        assert!(!fresh(now - Duration::from_secs(31)));
        assert!(fresh(now + Duration::from_secs(5)), "skewed clocks are not stale previews");
        // A preview that vanished between the freshness check and the read is captured again.
        assert!(!preview_fresh(std::path::Path::new("/nonexistent-hydroxl-preview.png")));
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(preview_fresh(file.path()));
    }
}
