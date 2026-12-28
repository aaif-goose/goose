#![recursion_limit = "256"]

#[allow(dead_code)]
#[path = "acp_common_tests/mod.rs"]
mod common_tests;
use common_tests::fixtures::agent::AcpAgentConnection;
use common_tests::fixtures::run_test;
#[cfg(feature = "code-mode")]
use common_tests::run_prompt_codemode;
use common_tests::{
    run_close_session, run_config_mcp, run_delete_session, run_load_mode, run_load_model,
    run_load_session_error, run_load_session_mcp, run_model_list, run_permission_persistence,
    run_prompt_basic, run_prompt_error, run_prompt_image, run_prompt_image_attachment,
    run_prompt_mcp, run_prompt_skill, run_shell, run_write_file,
};

#[test]
fn test_config_mcp() {
    run_test(async { run_config_mcp::<AcpAgentConnection>().await });
}

#[test]
fn test_close_session() {
    run_test(async { run_close_session::<AcpAgentConnection>().await });
}

#[test]
#[ignore = "delete is a server-side custom method not routed through the provider"]
fn test_delete_session() {
    run_test(async { run_delete_session::<AcpAgentConnection>().await });
}

#[test]
fn test_write_file() {
    run_test(async { run_write_file::<AcpAgentConnection>().await });
}

#[test]
#[ignore = "TODO: implement load_session in the ACP agent fixture"]
fn test_load_mode() {
    run_test(async { run_load_mode::<AcpAgentConnection>().await });
}

#[test]
#[ignore = "TODO: implement load_session in the ACP agent fixture"]
fn test_load_model() {
    run_test(async { run_load_model::<AcpAgentConnection>().await });
}

#[test]
#[ignore = "TODO: implement load_session in the ACP agent fixture"]
fn test_load_session_error_session_not_found() {
    run_test(async { run_load_session_error::<AcpAgentConnection>().await });
}

#[test]
#[ignore = "TODO: implement load_session in the ACP agent fixture"]
fn test_load_session_mcp() {
    run_test(async { run_load_session_mcp::<AcpAgentConnection>().await });
}

#[test]
fn test_model_list() {
    run_test(async { run_model_list::<AcpAgentConnection>().await });
}

#[test]
fn test_permission_persistence() {
    run_test(async { run_permission_persistence::<AcpAgentConnection>().await });
}

#[test]
fn test_prompt_basic() {
    run_test(async { run_prompt_basic::<AcpAgentConnection>().await });
}

#[test]
#[cfg(feature = "code-mode")]
fn test_prompt_codemode() {
    run_test(async { run_prompt_codemode::<AcpAgentConnection>().await });
}

#[test]
#[ignore = "ensure_session lazy-creates sessions so deleted ones reappear"]
fn test_prompt_error_session_not_found() {
    run_test(async { run_prompt_error::<AcpAgentConnection>().await });
}

#[test]
fn test_prompt_image() {
    run_test(async { run_prompt_image::<AcpAgentConnection>().await });
}

#[test]
fn test_prompt_image_attachment() {
    run_test(async { run_prompt_image_attachment::<AcpAgentConnection>().await });
}

#[test]
fn test_prompt_mcp() {
    run_test(async { run_prompt_mcp::<AcpAgentConnection>().await });
}

#[test]
fn test_prompt_skill() {
    run_test(async { run_prompt_skill::<AcpAgentConnection>().await });
}

#[test]
fn test_shell() {
    run_test(async { run_shell::<AcpAgentConnection>().await });
}
