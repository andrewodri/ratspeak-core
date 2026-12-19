//! With `link_mtu_discovery = no`, Ratspeak's Direct Links signal the base MTU
//! and the message Resource keeps to it.

#[path = "common/link_mtu.rs"]
mod link_mtu;

use link_mtu::{BASE_MTU, send_one};

#[tokio::test(flavor = "multi_thread")]
async fn direct_links_signal_the_base_mtu_without_discovery() {
    let (tap, _) = send_one(false).await;
    assert_eq!(tap.link_request_mtus, vec![BASE_MTU]);
    assert!(tap.largest_resource_part > 0 && tap.largest_resource_part <= BASE_MTU as usize);
}
