#[path = "phone-network-bench/runner.rs"]
mod runner;
use display_transport::media_probe::ProbeResult;
use runner::run;
use std::path::Path;

#[unsafe(no_mangle)]
/// Runs on the benchmark application's background queue.
///
/// # Safety
/// All arguments must be valid, non-null NUL-terminated strings for this call.
pub unsafe extern "C" fn ld_phone_network_bench(
    dir: *const std::ffi::c_char,
    addr: *const std::ffi::c_char,
    suite: *const std::ffi::c_char,
) -> i32 {
    let result = (|| -> ProbeResult {
        let dir = unsafe { std::ffi::CStr::from_ptr(dir) }.to_str()?;
        let suite = unsafe { std::ffi::CStr::from_ptr(suite) }.to_str()?;
        let addr = unsafe { std::ffi::CStr::from_ptr(addr) }.to_str()?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(run(Path::new(dir), addr.parse()?, true, suite))
    })();
    if let Err(error) = result {
        eprintln!("Transport benchmark failed: {error}");
        return 1;
    }
    0
}
