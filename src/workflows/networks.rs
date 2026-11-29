use super::*;
use crate::backend::network::{HostNetwork, NetworkKind, physical_interfaces};

pub fn virtual_network() -> FormSpec {
    FormSpec::new(
        "New virtual network",
        "Create",
        vec![
            F::text("Name", "hydroxl"),
            F::choice(
                "Type",
                &[
                    ("nat", NetworkKind::Nat.label()),
                    ("hostonly", NetworkKind::HostOnly.label()),
                    ("isolated", NetworkKind::Isolated.label()),
                ],
                "nat",
            ),
            F::text("Subnet", "192.168.150.0/24"),
        ],
        |v| {
            Ok(Job::Network(HostNetwork::Virtual {
                name: v[0].trim().into(),
                kind: match v[1].as_str() {
                    "hostonly" => NetworkKind::HostOnly,
                    "isolated" => NetworkKind::Isolated,
                    _ => NetworkKind::Nat,
                },
                subnet: v[2].trim().into(),
            }))
        },
    )
    // An isolated network has no addresses to hand out, so it asks for no subnet.
    .visible(|index, v| index != 2 || v[1] != "isolated")
    .note(
        "NAT guests reach the internet through the host. Host-only guests reach the host, \
         not the internet. Isolated guests reach only each other. No DHCP.",
    )
}

pub fn host_bridge() -> FormSpec {
    let interfaces = physical_interfaces();
    let choices: Vec<(&str, &str)> = interfaces.iter().map(|i| (i.as_str(), i.as_str())).collect();
    if choices.is_empty() {
        return FormSpec::new("New host bridge", "Create", vec![], |_| {
            bail!("No wired interface is available.")
        })
        .note("No wired interface is available.")
        .unavailable();
    }
    FormSpec::new(
        "New host bridge",
        "Create bridge",
        vec![F::text("Name", "br0"), F::choice("Interface", &choices, choices[0].0)],
        |v| {
            Ok(Job::Network(HostNetwork::Bridge {
                name: v[0].trim().into(),
                interface: v[1].clone(),
            }))
        },
    )
    .note("The interface's connection moves to the bridge and may drop briefly.")
    .danger()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_type_choice_maps_to_its_network_kind() -> Result<()> {
        let form = virtual_network();
        let defaults: Vec<_> = form.fields.iter().map(|field| field.value.clone()).collect();
        for choice in ["nat", "hostonly", "isolated"] {
            let mut values = defaults.clone();
            values[1] = choice.into();
            match (choice, (form.submit)(&values)?) {
                (
                    "nat",
                    Job::Network(HostNetwork::Virtual {
                        name,
                        kind: NetworkKind::Nat,
                        subnet,
                    }),
                ) => {
                    assert_eq!((name.as_str(), subnet.as_str()), ("hydroxl", "192.168.150.0/24"));
                }
                (
                    "hostonly",
                    Job::Network(HostNetwork::Virtual {
                        kind: NetworkKind::HostOnly,
                        ..
                    }),
                ) => {}
                (
                    "isolated",
                    Job::Network(HostNetwork::Virtual {
                        kind: NetworkKind::Isolated,
                        ..
                    }),
                ) => {}
                _ => bail!("the type choice did not map to its network kind"),
            }
        }
        Ok(())
    }
}
