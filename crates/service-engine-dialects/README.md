# service-engine-dialects

Internal crate of [`service-engine`](https://crates.io/crates/service-engine), the Rust port of the
Node.js `service-engine` package. It is published only because the `service-engine` crate depends on it.

**Don't depend on this crate directly.** Add `service-engine` instead. It re-exports the public API,
and this crate's API can change in any release without notice.
