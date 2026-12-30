use rustls::crypto::{ring, CryptoProvider};

mod again {
    use rustls::crypto::ring::default_provider;

    pub fn install() -> bool {
        default_provider().install_default().is_ok()
    }
}

fn main() {
    println!("{}", CryptoProvider::get_default().is_some());
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("install the provider");
    println!("{}", CryptoProvider::get_default().is_some());
    println!("{}", again::install());
    println!("{}", CryptoProvider::install_default(ring::default_provider()).is_err());
}
