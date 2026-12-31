//! Devices that join one member of a network and so join all of it.

use super::{
    remote::{pair_through_cable, renderer},
    *,
};
use frameport_core::{api::WorkerEntry, peer::PeerRecord};

/// Waits until `device` trusts exactly the devices called `names`.
async fn trusts(device: &Device, names: &[&str]) -> Vec<PeerRecord> {
    soon(async {
        loop {
            let known: Vec<PeerRecord> = device.call(Request::DevicesList).await;
            let trusted: Vec<_> = known.iter().filter(|p| !p.revoked).map(|p| p.name.as_str()).collect();
            if trusted.len() == names.len() && names.iter().all(|n| trusted.contains(n)) {
                return known;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}

async fn connected_worker(device: &Device, name: &str) {
    soon(async {
        loop {
            let workers: Vec<WorkerEntry> = device.call(Request::WorkersList).await;
            if workers.iter().any(|w| w.name == name && w.connected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

fn controller(name: &str) -> Settings {
    Settings { simulated_renderer: false, ..settings(name) }
}

#[tokio::test]
async fn a_device_that_pairs_with_one_member_joins_the_whole_network() {
    let (desk, studio, laptop, attic) = tokio::join!(
        Device::with(controller("Desk")),
        Device::with(renderer("Studio")),
        Device::with(controller("Laptop")),
        Device::with(renderer("Attic")),
    );
    let _studio = pair_through_cable(&desk, &studio).await;
    // The laptop only ever meets the studio.
    let _laptop = pair_through_cable(&laptop, &studio).await;
    let known = trusts(&laptop, &["Studio", "Desk"]).await;
    let desk_there = known.iter().find(|p| p.name == "Desk").unwrap();
    let studio_id = known.iter().find(|p| p.name == "Studio").unwrap().id.clone();
    assert_eq!(desk_there.introduced_by.as_ref(), Some(&studio_id));
    trusts(&desk, &["Studio", "Laptop"]).await;
    trusts(&studio, &["Desk", "Laptop"]).await;

    // A worker that joins through the desk renders for the laptop too.
    let _attic = pair_through_cable(&desk, &attic).await;
    trusts(&laptop, &["Studio", "Desk", "Attic"]).await;
    trusts(&attic, &["Studio", "Desk", "Laptop"]).await;
    connected_worker(&laptop, "Attic").await;
    let request = SubmitShot { worker: Some("Attic".into()), ..laptop.request(shot("intro")) };
    let job = laptop.try_submit(request).await.unwrap().jobs.remove(0);
    laptop.completes(&job.id).await;
    assert_eq!(laptop.delivered(), three("intro"));
}

#[tokio::test]
async fn a_device_removed_on_one_member_leaves_the_whole_network() {
    let (desk, studio, laptop) = tokio::join!(
        Device::with(controller("Desk")),
        Device::with(renderer("Studio")),
        Device::with(controller("Laptop")),
    );
    let _studio = pair_through_cable(&desk, &studio).await;
    let _laptop = pair_through_cable(&laptop, &studio).await;
    let known = trusts(&desk, &["Studio", "Laptop"]).await;
    trusts(&laptop, &["Studio", "Desk"]).await;
    connected_worker(&laptop, "Studio").await;

    let studio_id = known.iter().find(|p| p.name == "Studio").unwrap().id.clone();
    let _: Empty = desk.call(Request::DevicesRevoke { peer_id: studio_id }).await;
    trusts(&laptop, &["Desk"]).await;
    // An older word from someone who has not heard yet does not bring it back.
    tokio::time::sleep(Duration::from_millis(300)).await;
    trusts(&desk, &["Laptop"]).await;
    trusts(&laptop, &["Desk"]).await;
}
