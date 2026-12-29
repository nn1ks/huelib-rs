//! Modifies the state of a specific light.

use huelib::resource::{light, Adjust, Alert};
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

    // Creates a new light modifier to turn on the light, set the saturation to 10 and decrement
    // the brightness by 40.
    let light_modifier = light::StateModifier::new()
        .with_on(true)
        .with_saturation(Adjust::Override(10))
        .with_alert(Alert::Select)
        .with_brightness(Adjust::Decrement(40));

    // Modify the attributes declared in `light_modifier` on the light with the id 1.
    let response = bridge.set_light_state("1", &light_modifier).unwrap();
    println!("{:?}", response);
}
