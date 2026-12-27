//! Seed expansion: turning a genesis's seed lists into dialable addresses.
//!
//! [`GenesisSpec`] carries two seed lists, matching the two bootstrap layers
//! below the DHT (see `docs/bootstrap/joining-and-sync.md` §2):
//!
//! - [`GenesisSpec::seeds`] — direct multiaddrs, baked into the client. They may
//!   embed DNS (`/dns4/host/udp/4001/quic-v1`), which the transport resolves at
//!   dial time.
//! - [`GenesisSpec::dns_seeds`] — bare hostnames an operator runs, so the peer
//!   set can rotate without shipping a new genesis file. Each is expanded to a
//!   `/dnsaddr/<name>` multiaddr: libp2p's DNS-discovery form, where a TXT
//!   lookup at `_dnsaddr.<name>` returns full multiaddrs of live peers.
//!
//! This is deliberately a *pure* string transform — no DNS call lives here, so
//! it is fully exercised by unit tests. The actual resolution is the transport's
//! job (libp2p's `dns` transport, enabled by the `libp2p` feature).

use crate::genesis::GenesisSpec;

/// Every seed of `spec` as a dialable multiaddr, in bootstrap order: the direct
/// seeds and the expanded DNS seeds **interleaved** (one from each layer per
/// step).
///
/// Interleaving is the *diverse bootstrapping* half of the anti-eclipse posture:
/// draining the whole direct list — which an operator may run as a single subnet
/// — before ever reaching the rotated DNS layer would let one subnet hand us our
/// entire first-contact set. Alternating layers means the first few dials spread
/// across both sources, and the per-[`SubnetId`](crate::SubnetId) admission cap
/// does the rest.
#[must_use]
pub fn dial_targets(spec: &GenesisSpec) -> Vec<String> {
    let mut targets = Vec::with_capacity(spec.seeds.len() + spec.dns_seeds.len());
    let mut direct = spec.seeds.iter();
    let mut dns = spec.dns_seeds.iter();
    loop {
        let mut pushed = false;
        if let Some(seed) = direct.next() {
            targets.push(seed.clone());
            pushed = true;
        }
        if let Some(name) = dns.next() {
            targets.push(dns_addr(name));
            pushed = true;
        }
        if !pushed {
            break;
        }
    }
    targets
}

/// Format a DNS-seed entry as a `/dnsaddr/<name>` multiaddr, passing through
/// anything already written as a multiaddr.
fn dns_addr(name: &str) -> String {
    let name = name.trim();
    if name.starts_with('/') {
        name.to_owned()
    } else {
        format!("/dnsaddr/{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_seeds_pass_through_and_dns_seeds_become_dnsaddr() {
        let spec = GenesisSpec::mainnet();
        let targets = dial_targets(&spec);

        // Direct seeds are already multiaddrs and are untouched.
        for seed in &spec.seeds {
            assert!(targets.contains(seed));
        }
        // Bare DNS-seed hostnames are expanded to the libp2p dnsaddr form.
        for name in &spec.dns_seeds {
            assert!(targets.contains(&format!("/dnsaddr/{name}")));
        }
        assert_eq!(targets.len(), spec.seeds.len() + spec.dns_seeds.len());
    }

    #[test]
    fn a_dns_seed_already_shaped_as_a_multiaddr_is_not_reprefixed() {
        let spec = GenesisSpec {
            seeds: Vec::new(),
            dns_seeds: vec!["/dns4/seed.argus.network/udp/4001/quic-v1".to_owned()],
            ..GenesisSpec::local("dev")
        };
        assert_eq!(
            dial_targets(&spec),
            vec!["/dns4/seed.argus.network/udp/4001/quic-v1".to_owned()]
        );
    }

    #[test]
    fn the_two_seed_layers_are_interleaved() {
        let spec = GenesisSpec {
            seeds: vec![
                "/ip4/10.0.0.1/udp/4001/quic-v1".to_owned(),
                "/ip4/10.0.0.2/udp/4001/quic-v1".to_owned(),
            ],
            dns_seeds: vec!["seed-a".to_owned(), "seed-b".to_owned()],
            ..GenesisSpec::local("dev")
        };
        // One direct, one DNS, alternating — never draining a layer first.
        assert_eq!(
            dial_targets(&spec),
            vec![
                "/ip4/10.0.0.1/udp/4001/quic-v1".to_owned(),
                "/dnsaddr/seed-a".to_owned(),
                "/ip4/10.0.0.2/udp/4001/quic-v1".to_owned(),
                "/dnsaddr/seed-b".to_owned(),
            ]
        );
    }

    #[test]
    fn an_uneven_seed_count_still_lists_every_seed() {
        let spec = GenesisSpec {
            seeds: vec!["/ip4/10.0.0.1/udp/4001/quic-v1".to_owned()],
            dns_seeds: vec!["seed-a".to_owned(), "seed-b".to_owned()],
            ..GenesisSpec::local("dev")
        };
        assert_eq!(
            dial_targets(&spec),
            vec![
                "/ip4/10.0.0.1/udp/4001/quic-v1".to_owned(),
                "/dnsaddr/seed-a".to_owned(),
                "/dnsaddr/seed-b".to_owned(),
            ]
        );
    }
}
