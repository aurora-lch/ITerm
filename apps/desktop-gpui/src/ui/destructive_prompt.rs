use gpui_kit::{App, PromptButton, PromptLevel, Task, Window};

pub(crate) fn confirm_destructive(
    window: &mut Window,
    message: &str,
    detail: Option<&str>,
    cancel: String,
    action: String,
    cx: &mut App,
) -> Task<bool> {
    #[cfg(target_os = "macos")]
    if let Some(answer) = appkit_prompt(window, message, detail, &cancel, &action, cx) {
        return answer;
    }

    let answer = window.prompt(
        PromptLevel::Warning,
        message,
        detail,
        &[PromptButton::cancel(cancel), PromptButton::new(action)],
        cx,
    );
    cx.foreground_executor()
        .spawn(async move { matches!(answer.await, Ok(1)) })
}

#[cfg(target_os = "macos")]
fn appkit_prompt(
    window: &Window,
    message: &str,
    detail: Option<&str>,
    cancel: &str,
    action: &str,
    cx: &App,
) -> Option<Task<bool>> {
    use block2::RcBlock;
    use objc2::{MainThreadMarker, Message};
    use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSAlertStyle, NSColor, NSView};
    use objc2_foundation::NSString;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let main_thread = MainThreadMarker::new()?;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // The borrowed AppKit handle identifies a live NSView. Retain it on the main
    // thread so we can present the sheet after GPUI finishes its window update.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() }.retain();
    let alert = NSAlert::new(main_thread);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(message));
    if let Some(detail) = detail {
        alert.setInformativeText(&NSString::from_str(detail));
    }
    let cancel_button = alert.addButtonWithTitle(&NSString::from_str(cancel));
    cancel_button.setKeyEquivalent(&NSString::from_str("\x1b"));
    let action_button = alert.addButtonWithTitle(&NSString::from_str(action));
    if objc2::available!(macos = 11.0) {
        action_button.setHasDestructiveAction(true);
    } else if objc2::available!(macos = 10.12.2) {
        action_button.setBezelColor(Some(&NSColor::systemRedColor()));
    }
    alert
        .window()
        .setInitialFirstResponder(Some(&action_button));

    Some(cx.foreground_executor().spawn(async move {
        let Some(parent) = view.window() else {
            return false;
        };
        let (sender, answer) = async_channel::bounded(1);
        alert.beginSheetModalForWindow_completionHandler(
            &parent,
            Some(&RcBlock::new(move |response| {
                let _ = sender.try_send(response == NSAlertSecondButtonReturn);
            })),
        );
        answer.recv().await.unwrap_or(false)
    }))
}
