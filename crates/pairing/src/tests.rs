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
