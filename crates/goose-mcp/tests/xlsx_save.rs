#![cfg(feature = "computer-controller")]

use anyhow::{Context, Result};
use goose_mcp::computercontroller::{XlsxOperation, XlsxToolParams};
use goose_mcp::ComputerControllerServer;
use rmcp::handler::server::wrapper::Parameters;
use std::fs;
use std::path::Path;

const SHEET: &str = "员工表";

fn create_workbook(path: &Path) -> Result<()> {
    let mut workbook = umya_spreadsheet::new_file();
    let worksheet = workbook.new_sheet(SHEET).expect("new worksheet");
    worksheet.cell_mut("B2").set_value_string("0012");
    worksheet.cell_mut("C2").set_value_number(100);
    umya_spreadsheet::writer::xlsx::write(&workbook, path)?;
    Ok(())
}

fn operation(path: &Path, operation: XlsxOperation) -> Parameters<XlsxToolParams> {
    Parameters(XlsxToolParams {
        path: path.to_str().expect("fixture path").to_owned(),
        operation,
        worksheet: Some(SHEET.to_owned()),
        range: None,
        search_text: None,
        case_sensitive: false,
        row: Some(2),
        col: Some(3),
        value: Some("12500".to_owned()),
    })
}

fn check_workbook(path: &Path, value: &str) -> Result<()> {
    let workbook = umya_spreadsheet::reader::xlsx::read(path)?;
    let worksheet = workbook.sheet_by_name(SHEET).context("missing worksheet")?;
    assert_eq!(worksheet.cell("B2").context("missing B2")?.value(), "0012");
    assert_eq!(worksheet.cell("C2").context("missing C2")?.value(), value);
    Ok(())
}

#[tokio::test]
async fn update_and_save_preserve_the_workbook_and_leave_other_scratch_files_alone() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("样表.xlsx");
    create_workbook(&path)?;
    let other_scratch = path.with_extension("xlsxtmp");
    fs::write(&other_scratch, b"another save")?;
    let server = ComputerControllerServer::new();

    for action in [XlsxOperation::UpdateCell, XlsxOperation::Save] {
        server
            .xlsx_tool(operation(&path, action))
            .await
            .expect("save workbook");
        check_workbook(&path, "12500")?;
        assert_eq!(fs::read(&other_scratch)?, b"another save");
        assert_eq!(fs::read_dir(directory.path())?.count(), 2);
    }
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn failed_replacement_leaves_the_original_workbook_readable() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("样表.xlsx");
    create_workbook(&path)?;
    let original = fs::read(&path)?;
    let server = ComputerControllerServer::new();

    let original_permissions = fs::metadata(&path)?.permissions();
    let mut read_only = original_permissions.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&path, read_only)?;
    let result = server
        .xlsx_tool(operation(&path, XlsxOperation::UpdateCell))
        .await;
    fs::set_permissions(&path, original_permissions)?;

    let error = result.expect_err("read-only workbook should block replacement");
    assert!(error.message.contains("Failed to replace Excel file"));
    assert_eq!(fs::read(&path)?, original);
    check_workbook(&path, "100")?;
    assert_eq!(fs::read_dir(directory.path())?.count(), 1);

    server
        .xlsx_tool(operation(&path, XlsxOperation::UpdateCell))
        .await
        .expect("save workbook after making it writable");
    check_workbook(&path, "12500")?;
    Ok(())
}
