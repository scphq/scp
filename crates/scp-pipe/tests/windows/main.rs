mod report;

#[cfg(windows)]
#[path = "../../helper/common.rs"]
mod common;
mod plan;
#[cfg(windows)]
mod process;
#[cfg(windows)]
mod runner;
#[cfg(windows)]
#[path = "../../helper/token.rs"]
mod token;

fn main() -> std::process::ExitCode {
    report::self_test();
    plan::self_test();
    #[cfg(not(windows))]
    {
        println!("scp-pipe windows cases: NOT RUN (not Windows)");
        std::process::ExitCode::SUCCESS
    }
    #[cfg(windows)]
    {
        let Some(launcher) = std::env::var_os("SCP_PIPE_LAUNCHER").filter(|p| !p.is_empty()) else {
            println!("scp-pipe windows cases: NOT RUN (SCP_PIPE_LAUNCHER unset)");
            return std::process::ExitCode::from(u8::from(std::env::var_os("CI").is_some()));
        };
        runner::run(launcher.into())
    }
}
