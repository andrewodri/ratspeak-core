//! Ratspeak's Direct Links signal the next-hop interface's hardware MTU, as
//! upstream's Link does for every request, and the message Resource then uses
//! the larger SDU.

#[path = "common/link_mtu.rs"]
mod link_mtu;

use link_mtu::{BASE_MTU, send_one};

#[tokio::test(flavor = "multi_thread")]
async fn direct_links_signal_the_next_hop_mtu() {
    let (tap, hardware_mtu) = send_one(true).await;
    let hardware_mtu = hardware_mtu.expect("TCP autoconfigures its MTU");
    assert!(hardware_mtu > BASE_MTU);
    assert_eq!(tap.link_request_mtus, vec![hardware_mtu]);
    assert!(
        tap.largest_resource_part > BASE_MTU as usize
            && tap.largest_resource_part <= hardware_mtu as usize,
        "Resource part of {} bytes on a {hardware_mtu}-byte link",
        tap.largest_resource_part
    );
}
