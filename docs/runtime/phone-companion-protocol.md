# Companion method compatibility

The ADB-forwarded HTTP transport is retired. See [Phone Control v2](phone-control-v2.md)
for the active link. Version 1 still identifies the internal request envelope
shared by the [Android dispatcher](../../android/phone-companion/app/src/main/java/com/skycua/phonecompanion/protocol/Protocol.kt)
and [Rust data types](../../crates/sky-cua-service/src/phone/protocol/mod.rs).

[Protocol checks](../../scripts/test_companion_contract.py) compare version
identifiers, application error codes and host method references. Direct-only
operations such as `sms.query` bypass the legacy method registry.

The [Android build](../../android/phone-companion/app/build.gradle.kts)
emits package and signing metadata for [installation checks](../../scripts/test_companion.py).
