use sha2::{Digest, Sha224, Sha384, Sha512_256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn main() {
    println!("{}", hex(&Sha224::digest(b"abc")));
    println!("{}", hex(&Sha384::digest("abc")));
    let mut hasher = Sha512_256::new();
    hasher.update(b"ab");
    hasher.update("c");
    println!("{}", hex(&hasher.finalize()));
    println!("{}", hex(&sha2::Sha512_256::digest(b"")));
}
