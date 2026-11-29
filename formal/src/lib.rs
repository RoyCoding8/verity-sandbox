//! Kani formal verification proof drivers for `verity-core`.
//! Run with: `cargo kani -p verity-formal`

#[cfg(kani)]
mod check_policy_laws;
#[cfg(kani)]
mod desktop_core_laws;
#[cfg(kani)]
mod hygiene_laws;
#[cfg(kani)]
mod json_laws;
#[cfg(kani)]
mod provider_laws;
#[cfg(kani)]
mod runtime_core_laws;
#[cfg(kani)]
mod scope_policy;
#[cfg(kani)]
mod session_laws;
#[cfg(kani)]
mod types_laws;
#[cfg(kani)]
mod verdict_gate;
