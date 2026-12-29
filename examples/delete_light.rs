//! Deletes a specific light.

use huelib::{bridge, Bridge};
use std::time::Duration;

fn main() {
    // Discover bridges in the local network and save the first IP address as `bridge_ip`.
    let bridge_ip = bridge::discover_nupnp().unwrap().pop().unwrap();

    // Get the certificate of the bridge, all other requests only accept this one.
    let certificate = bridge::fetch_certificate(bridge_ip, Duration::from_secs(10)).unwrap();

    // Register a new user.
    let username = bridge::register_user(bridge_ip, "huelib-rs example", &certificate).unwrap();

    // Create a new bridge.
    let bridge = Bridge::new(bridge_ip, username, &certificate);

    // Deletes the light with the id 1.
    match bridge.delete_light("1") {
        Ok(_) => println!("Deleted light"),
        Err(e) => println!("Failed to delete light: {}", e),
    };
}
