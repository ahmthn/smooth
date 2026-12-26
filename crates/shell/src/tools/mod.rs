pub mod action;
pub mod broker;
pub mod capture;
pub mod launch;
pub mod migration;
pub mod settings;
#[cfg(test)]
mod tests;

use action::ToolAction;

pub fn run_cli(args: &[String]) -> i32 {
    let action = match ToolAction::parse_cli(args) {
        Ok(action) => action,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    ultrass_runtime::run_tool_action(smooth_platform::util::data_dir(), action, crate::win::there())
}
