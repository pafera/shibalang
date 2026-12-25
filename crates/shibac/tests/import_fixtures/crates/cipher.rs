use chacha20poly1305::{
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
    ChaCha20Poly1305, Key, Nonce, XChaCha20Poly1305, XNonce,
};
fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}
struct Dek([u8; 32]);
fn main() {
    let key: Vec<u8> = (0x80..0xa0).collect();
    let iv: Vec<u8> = (0x40..0x58).collect();
    let aad = [
        0x50, 0x51, 0x52, 0x53, 0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7,
    ];
    let text = "Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let c = XChaCha20Poly1305::new_from_slice(&key).unwrap();
    let sealed = c
        .encrypt(
            XNonce::from_slice(&iv),
            Payload {
                msg: text.as_bytes(),
                aad: &aad,
            },
        )
        .unwrap();
    println!("{}", hex(&sealed));
    println!(
        "{}",
        c.decrypt(
            XNonce::from_slice(&iv),
            Payload {
                msg: &sealed,
                aad: &aad
            }
        )
        .unwrap()
            == text.as_bytes()
    );
    println!("{:?}", c.decrypt(XNonce::from_slice(&iv), sealed.as_ref()));
    println!(
        "{}",
        c.decrypt(XNonce::from_slice(&iv), &sealed[..5])
            .unwrap_err()
    );
    let e = XChaCha20Poly1305::new_from_slice(&key[1..]).err().unwrap();
    println!("{e} {e:?}");
    let d = Dek([7; 32]);
    let mut x = [0u8; 24];
    let c = XChaCha20Poly1305::new(d.0.as_ref().into());
    let mut total = 0u64;
    for n in 0..200usize {
        x[n % 24] ^= n as u8;
        let msg: Vec<u8> = (0..n * 3).map(|i| (i * 7 + n) as u8).collect();
        let out = c.encrypt(&x.into(), msg.as_slice()).unwrap();
        for b in &out {
            total = total.rotate_left(5) ^ *b as u64;
        }
        x[(n + 5) % 24] ^= out[out.len() - 1];
    }
    println!("{total}");
    let k = Key::from_slice(b"an example very very secret key.");
    let n = Nonce::from_slice(b"unique nonce");
    println!(
        "{}",
        hex(&ChaCha20Poly1305::new(k)
            .encrypt(n, b"plaintext message".as_ref())
            .unwrap())
    );
    let k = ChaCha20Poly1305::generate_key(&mut OsRng);
    let n = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    println!("{} {} {}", k.len(), n.len(), n.as_slice().len());
    println!("{:?}", XNonce::from([3u8; 24]));
    let back: [u8; 24] = XNonce::from([3u8; 24]).into();
    println!("{}", back[0]);
}
