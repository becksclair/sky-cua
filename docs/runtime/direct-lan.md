# Direct LAN (phone-control.v2) without Tailscale

## Listeners and enrollment

The [listener](../../crates/sky-cua-service/src/phone/direct/mod.rs) accepts
wildcard binds for machines switching between WiFi and USB tethering.
Enroll with a reachable interface address. The [companion validator](../../android/phone-companion/app/src/main/java/com/skycua/phonecompanion/direct/Enrollment.kt)
checks the advertised endpoint separately. Public endpoints require TLS.

`status(component="phone")` reports `DirectLanCandidates` for QR generation.
An explicit `direct_advertised_endpoint` overrides [interface discovery](../../crates/sky-cua-service/src/phone/direct/lan.rs).
Enrollment pins the endpoint. If DHCP changes the host address and the phone
reports `HostUnreachable`, enroll again with the new address.

## Network exposure

LAN and tether `ws://` traffic is cleartext. Enrollment authenticates devices
without encrypting the stream. Restrict listener access to trusted interfaces.
