use super::{Definition, archive::contained, vmdk::validate_vmdk};
use crate::backend::MEMORY_MIB;
use anyhow::{Context, Result, bail};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
};
fn is(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}

fn attr<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes().find(|a| a.name() == name).map(|a| a.value())
}

fn child_text<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.children().find(|n| is(*n, name)).and_then(|n| n.text())
}

fn memory_mib(quantity: u64, unit: &str) -> Result<u64> {
    let unit = unit.to_lowercase().replace(' ', "");
    let bytes_per_unit = match unit.as_str() {
        "" | "megabytes" | "megabyte" | "mb" | "byte*2^20" | "bytes*2^20" => 1u64 << 20,
        "gigabytes" | "gigabyte" | "gb" | "byte*2^30" | "bytes*2^30" => 1u64 << 30,
        "kilobytes" | "kb" | "byte*2^10" | "bytes*2^10" => 1u64 << 10,
        "byte" | "bytes" => 1,
        "byte*10^6" | "bytes*10^6" => 1_000_000,
        "byte*10^9" | "bytes*10^9" => 1_000_000_000,
        "byte*10^3" | "bytes*10^3" => 1_000,
        _ => bail!("The appliance uses an unsupported memory unit."),
    };
    Ok(quantity
        .checked_mul(bytes_per_unit)
        .context("The appliance memory size is too large.")?
        .div_ceil(1 << 20))
}

pub(crate) fn parse(descriptor: &Path) -> Result<Definition> {
    let xml = fs::read_to_string(descriptor).context("Could not read the OVF descriptor.")?;
    let doc = roxmltree::Document::parse(&xml).context("The OVF descriptor is invalid.")?;
    if !is(doc.root_element(), "Envelope") {
        bail!("Choose an OVF descriptor or an OVA appliance.");
    }
    let systems: Vec<_> = doc.descendants().filter(|n| is(*n, "VirtualSystem")).collect();
    if systems.len() != 1 {
        bail!("Import an appliance containing exactly one virtual machine.");
    }
    let system = systems[0];
    let name = child_text(system, "Name")
        .or_else(|| attr(system, "id"))
        .unwrap_or("Imported machine")
        .to_owned();
    let mut cpus = 1;
    let mut memory = 2048;
    let mut networks = 0;
    let mut attached = Vec::new();
    for item in system.descendants().filter(|n| is(*n, "Item")) {
        match child_text(item, "ResourceType").unwrap_or("").trim() {
            "3" => {
                cpus = child_text(item, "VirtualQuantity")
                    .unwrap_or("1")
                    .trim()
                    .parse()
                    .context("The appliance CPU count is invalid.")?
            }
            "4" => {
                memory = memory_mib(
                    child_text(item, "VirtualQuantity")
                        .unwrap_or("2048")
                        .trim()
                        .parse()
                        .context("The appliance memory size is invalid.")?,
                    child_text(item, "AllocationUnits").unwrap_or("byte * 2^20"),
                )?
            }
            "10" => networks += 1,
            "17" => {
                let resource = child_text(item, "HostResource")
                    .context("An appliance disk has no reference.")?
                    .trim();
                let id = resource
                    .strip_prefix("ovf:/disk/")
                    .or_else(|| resource.strip_prefix("/disk/"))
                    .context("The appliance uses an unsupported disk reference.")?;
                attached.push(id.to_owned());
            }
            _ => {}
        }
    }
    if cpus == 0 || cpus > 256 || !MEMORY_MIB.contains(&memory) {
        bail!("The appliance hardware allocation is outside supported limits.");
    }
    let references: BTreeMap<_, _> = doc
        .descendants()
        .filter(|n| is(*n, "File"))
        .filter_map(|n| Some((attr(n, "id")?.to_owned(), attr(n, "href")?.to_owned())))
        .collect();
    let declared: Vec<_> = doc
        .descendants()
        .filter(|n| is(*n, "Disk"))
        .filter_map(|n| Some((attr(n, "diskId")?.to_owned(), attr(n, "fileRef")?.to_owned())))
        .collect();
    let definitions: BTreeMap<_, _> = declared.iter().cloned().collect();
    // Respect virtual hardware attachment order. Do not import unused disks as boot disks.
    if attached.is_empty() {
        // Fall back to the DiskSection's document order, not the map's lexicographic
        // key order, so the first declared disk stays the boot disk.
        let mut seen = HashSet::new();
        attached
            .extend(declared.into_iter().map(|(id, _)| id).filter(|id| seen.insert(id.clone())));
    }
    if attached.is_empty() {
        bail!("The appliance contains no disk images.");
    }
    let parent = descriptor.parent().context("The descriptor folder is missing.")?;
    let mut disks = Vec::new();
    for id in attached {
        let reference =
            definitions.get(&id).context("A disk is missing from the OVF disk section.")?;
        let href = references
            .get(reference)
            .context("A disk image is missing from the OVF references.")?;
        let path = contained(parent, href)?;
        validate_vmdk(&path, parent)?;
        disks.push(path);
    }
    let uefi = system.descendants().any(|n| {
        (is(n, "Config")
            && attr(n, "key").is_some_and(|v| v.eq_ignore_ascii_case("firmware"))
            && attr(n, "value").is_some_and(|v| v.eq_ignore_ascii_case("efi")))
            || (is(n, "Firmware")
                && attr(n, "type").is_some_and(|v| v.to_ascii_lowercase().contains("efi")))
    });
    let hint = system
        .descendants()
        .filter_map(|n| attr(n, "value").or_else(|| n.text()))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let architecture = if hint.contains("aarch64") || hint.contains("arm64") {
        "aarch64"
    } else if hint.contains("i386") || hint.contains("i686") {
        "i686"
    } else {
        "x86_64"
    }
    .to_owned();
    Ok(Definition {
        name,
        cpus,
        memory_mib: memory,
        disks,
        networks,
        uefi,
        architecture,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn appliance(items: &str, disks: &str) -> String {
        format!(
            "<Envelope xmlns:ovf='http://schemas.dmtf.org/ovf/envelope/1' xmlns:rasd='http://schemas.dmtf.org/wbem/wscim/1/cim-schema/2/CIM_ResourceAllocationSettingData'>{disks}\
<VirtualSystem ovf:id='machine'>{items}</VirtualSystem></Envelope>"
        )
    }

    #[test]
    fn falls_back_to_document_order_disks() -> Result<()> {
        let folder = tempfile::tempdir()?;
        for name in ["disk1.vmdk", "disk2.vmdk", "disk10.vmdk"] {
            fs::write(folder.path().join(name), "# Disk DescriptorFile\n")?;
        }
        let descriptor = folder.path().join("machine.ovf");
        fs::write(
            &descriptor,
            appliance(
                "",
                "<References><File ovf:id='f1' ovf:href='disk1.vmdk'/><File ovf:id='f2' ovf:href='disk2.vmdk'/><File ovf:id='f10' ovf:href='disk10.vmdk'/></References>\
<DiskSection><Disk ovf:diskId='disk1' ovf:fileRef='f1'/><Disk ovf:diskId='disk2' ovf:fileRef='f2'/><Disk ovf:diskId='disk10' ovf:fileRef='f10'/></DiskSection>",
            ),
        )?;
        let definition = parse(&descriptor)?;
        let expected = ["disk1.vmdk", "disk2.vmdk", "disk10.vmdk"]
            .iter()
            .map(|name| folder.path().join(name).canonicalize())
            .collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(definition.disks, expected);
        Ok(())
    }

    #[test]
    fn rejects_memory_outside_the_supported_range() -> Result<()> {
        let folder = tempfile::tempdir()?;
        fs::write(folder.path().join("disk1.vmdk"), "# Disk DescriptorFile\n")?;
        let disks = "<References><File ovf:id='f1' ovf:href='disk1.vmdk'/></References>\
<DiskSection><Disk ovf:diskId='disk1' ovf:fileRef='f1'/></DiskSection>";
        let memory = |quantity: &str| {
            appliance(
                &format!(
                    "<Item><rasd:ResourceType>4</rasd:ResourceType>\
<rasd:VirtualQuantity>{quantity}</rasd:VirtualQuantity>\
<rasd:AllocationUnits>byte * 2^20</rasd:AllocationUnits></Item>"
                ),
                disks,
            )
        };
        let descriptor = folder.path().join("machine.ovf");
        // Two TiB is past the application-wide memory limit; 64 MiB stays importable.
        fs::write(&descriptor, memory("2097152"))?;
        assert!(parse(&descriptor).is_err());
        fs::write(&descriptor, memory("64"))?;
        parse(&descriptor)?;
        Ok(())
    }
}
