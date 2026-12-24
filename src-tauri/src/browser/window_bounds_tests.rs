use super::*;
use crate::detached_window::WorkspaceWindows;
use tauri::test::{mock_context, noop_assets};
use tauri::{WebviewWindowBuilder, window::WindowBuilder};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

// Read the actual WebView2 container. Wry's bounds() itself can report a position
// relative to the old parent, masking an incorrectly placed child.
fn screen_rect(page: &tauri::Webview) -> windows::Win32::Foundation::RECT {
    let (tx, rx) = std::sync::mpsc::channel();
    page.with_webview(move |platform| {
        let mut container = Default::default();
        let mut rect = Default::default();
        unsafe {
            platform.controller().ParentWindow(&mut container).unwrap();
            GetWindowRect(container, &mut rect).unwrap();
        }
        tx.send(rect).unwrap();
    })
    .unwrap();
    rx.try_recv().unwrap()
}

#[test]
fn reparented_page_uses_destination_client_bounds() {
    let profile = tempfile::tempdir().unwrap();
    let app = tauri::Builder::default()
        .any_thread()
        .manage(BrowserHost::default())
        .manage(WorkspaceWindows::default())
        .build(mock_context(noop_assets()))
        .unwrap();
    // Separate the two client origins by more than the page width, even on a
    // single monitor. Both windows stay hidden and load no external content.
    let blank = WebviewUrl::External(Url::parse("about:blank").unwrap());
    let source = WindowBuilder::new(&app, "source")
        .visible(false)
        .position(600.0, 160.0)
        .build()
        .unwrap();
    let destination = WebviewWindowBuilder::new(&app, MAIN_WEBVIEW_LABEL, blank.clone())
        .visible(false)
        .position(20.0, 20.0)
        .data_directory(profile.path().to_owned())
        .build()
        .unwrap();
    let caller = app.get_webview(MAIN_WEBVIEW_LABEL).unwrap();
    let id = "test-page";
    let page = source
        .add_child(
            WebviewBuilder::new(webview_label(id), blank).data_directory(profile.path().to_owned()),
            PhysicalPosition::new(0, 0),
            PhysicalSize::new(200u32, 150u32),
        )
        .unwrap();
    let host = app.state::<BrowserHost>();
    {
        let mut inner = lock_host(&host).unwrap();
        inner.owner_label = Some(source.label().into());
        inner.insert(
            id.into(),
            BrowserNativePage {
                label: page.label().into(),
                local_grant: None,
                view_mode: BrowserViewMode::Desktop,
                last_http_url: None,
                last_location: None,
                location_probe: 0,
            },
        );
    }
    let origin = destination.inner_position().unwrap();
    assert!(origin.x.abs_diff(source.inner_position().unwrap().x) > 320);
    tauri::async_runtime::block_on(async {
        browser_claim_host(
            app.handle().clone(),
            caller.clone(),
            app.state(),
            host.clone(),
            None,
            None,
        )
        .await
        .unwrap();
        for (x, y, width, height) in [(0, 124, 320, 240), (12, 92, 280, 210)] {
            let input = BrowserBoundsInput {
                page_id: id.into(),
                bounds: BrowserBoundsVm {
                    x: x.into(),
                    y: y.into(),
                    width: width.into(),
                    height: height.into(),
                },
            };
            browser_set_bounds(caller.clone(), app.handle().clone(), host.clone(), input)
                .await
                .unwrap();
            let rect = screen_rect(&page);
            assert_eq!(
                (
                    rect.left - origin.x,
                    rect.top - origin.y,
                    rect.right - rect.left,
                    rect.bottom - rect.top
                ),
                (x, y, width, height)
            );
        }
    });
}
