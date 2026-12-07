use super::{
    Identity, MAX_CERTIFICATE_BYTES, PairingError, TrustStore, fingerprint, load_identity,
    read_limited, valid_label, write_new,
};
use std::{
    error::Error,
    ffi::OsString,
    io::{self, BufRead, IsTerminal, Read, Write},
    path::Path,
};

const USAGE: &str =
    "Pairing commands: export FILE, fingerprint, trust LABEL FILE, list, forget LABEL";

/// Call from the same executable as the display session so the OS recognizes its identity.
pub fn run_cli(args: &[OsString]) -> Result<(), Box<dyn Error>> {
    match args {
        [command, path] if command == "export" => {
            let identity = load_identity()?;
            write_new(Path::new(path), identity.certificate_der())?;
            print_fingerprint(&identity);
        }
        [command] if command == "fingerprint" => print_fingerprint(&load_identity()?),
        [command, label, path] if command == "trust" => {
            let label = label
                .to_str()
                .filter(|label| valid_label(label))
                .ok_or(PairingError::InvalidLabel)?;
            let certificate = read_limited(Path::new(path), MAX_CERTIFICATE_BYTES as u64)?
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "public certificate was not found")
                })?;
            if certificate.is_empty() {
                return Err(PairingError::InvalidRecord.into());
            }
            let input = io::stdin();
            if !input.is_terminal() {
                return Err("Pairing requires an interactive terminal".into());
            }
            print!(
                "Read the SHA-256 fingerprint directly from the peer's screen.\nEnter all 64 hexadecimal digits to trust '{label}': "
            );
            io::stdout().flush()?;
            let expected = read_fingerprint(&mut input.lock())?;
            TrustStore::user()?.add(label, &certificate, expected)?;
            println!(
                "Paired with '{label}'. Confirm this device's fingerprint on the peer as well."
            );
        }
        [command] if command == "list" => {
            for label in TrustStore::user()?.labels()? {
                println!("{label}");
            }
        }
        [command, label] if command == "forget" => {
            let label = label.to_str().ok_or(PairingError::InvalidLabel)?;
            TrustStore::user()?.forget(label)?;
            println!("Removed the trust pin for '{label}'.");
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn print_fingerprint(identity: &Identity) {
    println!(
        "{}",
        hex::encode_upper(fingerprint(identity.certificate_der()))
    );
}

pub(crate) fn read_fingerprint(input: &mut impl BufRead) -> Result<[u8; 32], PairingError> {
    // 64 digits, optional CR and newline. Allow one extra byte to detect overflow.
    let mut line = String::new();
    input.take(67).read_line(&mut line)?;
    let digit_line = line
        .strip_suffix('\n')
        .ok_or(PairingError::InvalidFingerprint)?;
    let digits = digit_line.strip_suffix('\r').unwrap_or(digit_line);
    let mut expected = [0; 32];
    hex::decode_to_slice(digits, &mut expected).map_err(|_| PairingError::InvalidFingerprint)?;
    Ok(expected)
}
