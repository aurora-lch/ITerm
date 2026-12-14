use gpui_kit::WeakEntity;

use super::*;

#[derive(Clone)]
pub(super) struct RemoteFile {
    pub(super) panel: WeakEntity<FilesWindow>,
    pub(super) entry: RemoteEntry,
}

impl Render for RemoteFile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded_md()
            .bg(cx.theme().background)
            .px_2()
            .py_1()
            .child(self.entry.name.clone())
    }
}

impl FilesWindow {
    pub(super) fn copy_from_server(
        &mut self,
        file: &RemoteFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ready() || file.panel == cx.weak_entity() {
            return;
        }
        let Some(directory) = self.directory.clone() else {
            return;
        };
        let Ok(Some(source)) = file
            .panel
            .read_with(cx, |view, _| view.connected().then(|| view.backend.clone()))
        else {
            self.status = tr("files-session-ended");
            cx.notify();
            return;
        };
        let entry = file.entry.clone();
        let name = entry.name.clone();
        self.status = tr_args("files-downloading", &[("name", &name)]);
        let target = self.backend.clone();
        let task = self
            .backend
            .runtime
            .spawn(async move { target.stage_remote_file(&source, entry, directory).await });
        self.run(
            task,
            Operation::Changing,
            move |this, result, window, cx| match result {
                Ok(staged) => this.transfer(
                    Transfer::Upload {
                        local: staged.local,
                        directory: staged.directory,
                        relay_name: staged.relay_name,
                    },
                    window,
                    cx,
                ),
                Err(error) => {
                    this.status = tr_args(
                        "files-action-failed",
                        &[("action", &tr("files-action-copy")), ("error", &error)],
                    )
                }
            },
            window,
            cx,
        );
    }
}
