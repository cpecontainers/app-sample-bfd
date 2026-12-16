# Contributing

Fixes, and results from gateway firmware this has not been run on, are
welcome. For anything larger, open an issue first.

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
docker build --target binaries -o out .   # static binaries per architecture
docker build --target test-mips64 .       # the tests on a big-endian CPU
```

CI fails a binary over the budget in `.github/workflows/ci.yml`. A
change that adds a dependency, a thread or a buffer states its cost in
the pull request: binary size and resident memory before and after.

A result from a gateway goes in `compatibility.yaml` and says which
firmware build it was run on. Write only about firmware whose source is
public or behaviour reachable through a standard interface (USP,
TR-069, TR-181 `SoftwareModules`, OCI). Do not describe a vendor's
firmware internals, and do not include an operator's name, a serial
number, an address or a credential anywhere.

Pull requests are squash-merged, so the title becomes the commit
subject: `type(area): summary`.
