# rs_ipnetwork

IP networks with the API of the Rust crate `ipnetwork` 0.21, for programs made by
`shibac import`.

```shiba
use rs_ipnetwork::IpNetwork

fn main() {
    let net: IpNetwork = "10.1.2.3/20".parse().unwrap()
    assert_eq(net.network().to_string(), "10.1.0.0")
    assert_eq(net.broadcast().to_string(), "10.1.15.255")
    assert(net.contains("10.1.9.9".parse().unwrap()), "inside")
}
```

A network derives as text with `Serialize` and `Deserialize`, as with the feature `serde`.

Differences from Rust: iterating over `0.0.0.0/0` also gives its last address, `new` is not
`const`, and a size becomes a number with `try_into()`, not `u32::try_from`.

Left out: the feature `schemars`. `IpNetworkIterator` prints with other field names.
