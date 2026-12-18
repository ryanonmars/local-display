use super::*;
use std::{fs, io::Cursor};

#[test]
fn identity_record_reloads_the_same_public_key_and_rejects_corruption() {
    let identity = Identity::generate().unwrap();
    let record = encode_identity(&identity);
    let restored = decode_identity(&record).unwrap();
    assert_eq!(restored.certificate_der(), identity.certificate_der());
    assert_eq!(
        restored.private_key_pkcs8_der(),
        identity.private_key_pkcs8_der()
    );
    assert!(matches!(
        decode_identity(&record[..5]),
        Err(PairingError::InvalidRecord)
    ));

    let other = Identity::generate().unwrap();
    assert!(
        Identity::from_pkcs8_der(identity.certificate_der(), other.private_key_pkcs8_der(),)
            .is_err()
    );
}

#[test]
fn rejects_wrong_fingerprint_and_requires_forget_before_replacing_pin() {
    let profile = tempfile::tempdir().unwrap();
    let trust = TrustStore::new(profile.path().to_path_buf());
    let first = Identity::generate().unwrap();
    let second = Identity::generate().unwrap();
    let first_fingerprint = fingerprint(first.certificate_der());
    let second_fingerprint = fingerprint(second.certificate_der());

    assert!(matches!(
        trust.add("peer1", first.certificate_der(), second_fingerprint),
        Err(PairingError::Transport(_))
    ));
    assert!(matches!(trust.get("peer1"), Err(PairingError::UnknownPeer)));
    trust
        .add("peer1", first.certificate_der(), first_fingerprint)
        .unwrap();
    assert!(matches!(
        trust.add("peer1", second.certificate_der(), second_fingerprint),
        Err(PairingError::AlreadyExists)
    ));
    assert_eq!(
        trust.read("peer1").unwrap()[RECORD_PREFIX_LEN..],
        *first.certificate_der()
    );
    trust.get("peer1").unwrap();
    assert_eq!(trust.labels().unwrap(), ["peer1"]);
    trust.forget("peer1").unwrap();
    assert!(matches!(trust.get("peer1"), Err(PairingError::UnknownPeer)));
    trust
        .add("peer1", second.certificate_der(), second_fingerprint)
        .unwrap();
}

#[test]
fn rejects_corrupt_and_oversize_pins_and_unsafe_labels() {
    let profile = tempfile::tempdir().unwrap();
    let trust = TrustStore::new(profile.path().to_path_buf());
    for label in ["", "..", "../outside", "X", "one/two", "one\\two"] {
        assert!(matches!(trust.get(label), Err(PairingError::InvalidLabel)));
    }

    let identity = Identity::generate().unwrap();
    let cert = identity.certificate_der();
    trust.add("peer1", cert, fingerprint(cert)).unwrap();
    let path = trust.path("peer1").unwrap();
    let mut edited = fs::read(&path).unwrap();
    edited[4] ^= 1;
    fs::write(&path, edited).unwrap();
    assert!(matches!(
        trust.get("peer1"),
        Err(PairingError::Transport(_))
    ));
    fs::write(&path, vec![0_u8; MAX_PIN_BYTES as usize + 1]).unwrap();
    assert!(matches!(trust.get("peer1"), Err(PairingError::TooLarge)));
}

#[test]
fn parses_a_complete_out_of_band_fingerprint_and_rejects_wrong_length() {
    let fingerprint = [0x1d; 32];
    let text = hex::encode_upper(fingerprint);
    assert_eq!(
        cli::read_fingerprint(&mut Cursor::new(format!("{text}\r\n"))).unwrap(),
        fingerprint
    );
    assert!(matches!(
        cli::read_fingerprint(&mut Cursor::new(format!("{}\n", &text[..62]))),
        Err(PairingError::InvalidFingerprint)
    ));
    assert!(matches!(
        cli::read_fingerprint(&mut Cursor::new(format!("{text}BAD\n"))),
        Err(PairingError::InvalidFingerprint)
    ));
}

#[test]
fn paired_devices_use_the_confirmed_name_or_legacy_local_label() {
    let directory = tempfile::tempdir().unwrap();
    let trust = TrustStore::new(directory.path().to_owned());
    let named = Identity::generate().unwrap();
    let legacy = Identity::generate().unwrap();
    let named_pin = fingerprint(named.certificate_der());
    let legacy_pin = fingerprint(legacy.certificate_der());
    trust
        .add_record(
            "pair-a",
            named.certificate_der(),
            named_pin,
            Some("Windows PC"),
        )
        .unwrap();
    trust
        .add("mac", legacy.certificate_der(), legacy_pin)
        .unwrap();
    let devices = trust.fingerprints().unwrap();
    assert_eq!(devices[&named_pin].name, "Windows PC");
    assert_eq!(devices[&named_pin].label, "pair-a");
    assert_eq!(devices[&legacy_pin].name, "mac");
    assert_eq!(trust.get("pair-a").unwrap().fingerprint(), named_pin);
}

#[test]
fn nickname_and_platform_persist_without_changing_the_legacy_pin() {
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity::generate().unwrap();
    let cert = identity.certificate_der();
    let pin = fingerprint(cert);
    let trust = TrustStore::new(directory.path().to_owned());
    trust.add("workspace", cert, pin).unwrap();
    let original_record = trust.read("workspace").unwrap();
    assert!(trust.rename_fingerprint(pin, "\n").is_err());
    assert!(trust.rename_fingerprint([0; 32], "Other Mac").is_err());

    trust.rename_fingerprint(pin, "  Office Mac  ").unwrap();
    trust.record_platform(pin, DevicePlatform::Mac).unwrap();

    let trust = TrustStore::new(directory.path().to_owned());
    assert_eq!(trust.fingerprints().unwrap()[&pin].name, "Office Mac");
    assert_eq!(
        trust.fingerprints().unwrap()[&pin].platform,
        Some(DevicePlatform::Mac)
    );
    assert_eq!(trust.read("workspace").unwrap(), original_record);
    assert_eq!(trust.get("workspace").unwrap().fingerprint(), pin);
}

#[test]
fn input_grants_require_an_explicit_choice_for_the_exact_trusted_identity() {
    let directory = tempfile::tempdir().unwrap();
    let trust = TrustStore::new(directory.path().to_owned());
    let first = Identity::generate().unwrap();
    let pin = fingerprint(first.certificate_der());
    let second = Identity::generate().unwrap();
    let other = fingerprint(second.certificate_der());
    assert!(matches!(
        trust.set_remote_input(pin, true),
        Err(PairingError::UnknownPeer)
    ));
    trust.add("a", first.certificate_der(), pin).unwrap();
    trust.add("b", second.certificate_der(), other).unwrap();
    let original = trust.read("a").unwrap();
    fs::write(
        trust.metadata_path(pin),
        br#"{"name":"Tablet","platform":"ipad_os"}"#,
    )
    .unwrap();
    assert!(!trust.remote_input_allowed("a", pin));
    assert_eq!(trust.fingerprints().unwrap()[&pin].name, "Tablet");
    trust.set_remote_input(pin, true).unwrap();
    trust.rename_fingerprint(pin, "Office").unwrap();
    trust.record_platform(pin, DevicePlatform::Ios).unwrap();
    let trust = TrustStore::new(directory.path().to_owned());
    assert!(trust.fingerprints().unwrap()[&pin].remote_input);
    assert!(trust.remote_input_allowed("a", pin));
    assert!(!trust.remote_input_allowed("b", pin));
    assert!(!trust.remote_input_allowed("b", other));
    assert_eq!(trust.read("a").unwrap(), original);
    trust.set_remote_input(pin, false).unwrap();
    assert!(!trust.remote_input_allowed("a", pin));
    assert_eq!(trust.fingerprints().unwrap()[&pin].name, "Office");
}

#[test]
fn invalid_metadata_and_repairing_never_restore_an_input_grant() {
    let directory = tempfile::tempdir().unwrap();
    let trust = TrustStore::new(directory.path().to_owned());
    let identity = Identity::generate().unwrap();
    let cert = identity.certificate_der();
    let pin = fingerprint(cert);
    trust.add("phone", cert, pin).unwrap();
    trust.set_remote_input(pin, true).unwrap();
    let saved = fs::read(trust.metadata_path(pin)).unwrap();
    fs::write(trust.metadata_path(pin), br#"{"remote_input":1}"#).unwrap();
    assert!(!trust.remote_input_allowed("phone", pin));
    trust.set_remote_input(pin, true).unwrap();
    trust.forget_fingerprint(pin).unwrap();
    assert!(!trust.metadata_path(pin).exists());
    fs::write(trust.metadata_path(pin), saved).unwrap();
    assert!(!trust.remote_input_allowed("phone", pin));
    trust.add("phone", cert, pin).unwrap();
    assert!(!trust.remote_input_allowed("phone", pin));
    trust.set_remote_input(pin, true).unwrap();
    trust.forget("phone").unwrap();
    assert!(!trust.remote_input_allowed("phone", pin));
}

#[test]
fn retired_receiver_is_hidden_without_touching_other_pins() {
    let directory = tempfile::tempdir().unwrap();
    let trust = TrustStore::new(directory.path().to_owned());
    let retired = Identity::generate().unwrap();
    let tablet = Identity::generate().unwrap();
    let retired_pin = fingerprint(retired.certificate_der());
    let tablet_pin = fingerprint(tablet.certificate_der());
    trust
        .add("retired", retired.certificate_der(), retired_pin)
        .unwrap();
    trust
        .add("tablet", tablet.certificate_der(), tablet_pin)
        .unwrap();
    trust
        .record_platform(tablet_pin, DevicePlatform::IpadOs)
        .unwrap();
    let legacy = br#"{"name":"Den","platform":"tvos"}"#;
    fs::write(trust.metadata_path(retired_pin), legacy).unwrap();

    let active = trust.fingerprints().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[&tablet_pin].platform, Some(DevicePlatform::IpadOs));
    assert_eq!(trust.get("tablet").unwrap().fingerprint(), tablet_pin);
    assert_eq!(trust.get("retired").unwrap().fingerprint(), retired_pin);
    assert_eq!(fs::read(trust.metadata_path(retired_pin)).unwrap(), legacy);
}

#[test]
fn forgetting_an_identity_removes_all_aliases_and_its_nickname() {
    let directory = tempfile::tempdir().unwrap();
    let trust = TrustStore::new(directory.path().to_owned());
    let first = Identity::generate().unwrap();
    let other = Identity::generate().unwrap();
    let pin = fingerprint(first.certificate_der());
    let other_pin = fingerprint(other.certificate_der());
    trust.add("legacy", first.certificate_der(), pin).unwrap();
    trust
        .add_record("named", first.certificate_der(), pin, Some("Same Name"))
        .unwrap();
    trust
        .add_record(
            "other",
            other.certificate_der(),
            other_pin,
            Some("Same Name"),
        )
        .unwrap();
    trust.rename_fingerprint(pin, "Desk monitor").unwrap();

    trust.forget_fingerprint(pin).unwrap();

    assert!(matches!(
        trust.get("legacy"),
        Err(PairingError::UnknownPeer)
    ));
    assert!(matches!(trust.get("named"), Err(PairingError::UnknownPeer)));
    assert_eq!(trust.get("other").unwrap().fingerprint(), other_pin);
    assert!(!trust.fingerprints().unwrap().contains_key(&pin));
    trust.add("legacy", first.certificate_der(), pin).unwrap();
    assert_eq!(trust.fingerprints().unwrap()[&pin].name, "legacy");
}
