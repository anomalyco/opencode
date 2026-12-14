// Desktop's built-in Microsoft Office plugin (`packages/gui-plugins/src/microsoft-office`):
// read-only previews of Word, Excel and PowerPoint files in the file view. One viewer per kind,
// as Desktop adds one `FileViewer` per kind. Bytes that are no Office Open XML package show the
// binary placeholder with why; the rest open in the host (`Office.OpenAsync`), whose engines lay
// them out on a thread of their own and draw their pages as vectors at the display's scale.

const plugin = require("@opencode/plugin");

let _machine = null;
function getMachine() {
    return _machine || (_machine = require("./machine"));
}

let _view = null;
function getView() {
    return _view || (_view = require("./view"));
}

module.exports = plugin.defineWindow((ctx) => {
    const I18n = ctx.GetService("I18n");
    const Office = ctx.GetService("Office");
    const changed = ctx.CreateSignal();
    let state = null;
    function getState() {
        return state || (state = getMachine().new());
    }
    const services = {
        I18n,
        Office,
        redraw() {
            changed.Fire();
        },
    };

    function run(effect) {
        if (effect.type === "open") {
            task.spawn(async () => {
                const file = await Office.OpenAsync(effect.path, effect.directory, effect.kind);
                dispatch({ type: "read", path: effect.path, attempt: effect.attempt, file });
            });
        } else if (effect.type === "close") {
            Office.Close(effect.document);
        }
    }

    function dispatch(event) {
        for (const effect of getMachine().step(getState(), event)) {
            run(effect);
        }
        changed.Fire();
    }

    function viewer(id, title, kind) {
        ctx.AddFileViewer({
            id,
            title,
            extensions: [kind],
            render(v, props) {
                const current = getState();
                const file = current.files[props.path];
                if (!file || file.kind !== kind || file.directory !== props.directory) {
                    // Shown for the first time: read and open it after this render.
                    task.defer(() => {
                        dispatch({ type: "shown", path: props.path, directory: props.directory, kind });
                    });
                    return getView().loading();
                }
                getMachine().touch(current, props.path);
                const status = file.status;
                const version = status.kind === "open" ? Office.Version(status.document) : 0;
                // The host's sheet: the tab picked, or the sheet a link in it went to.
                const active = status.kind === "open" ? Office.Sheet(status.document) : 1;
                return v.Memo(
                    `office-${props.path}`,
                    `${status.kind}:${version}:${active}:${changed.Version()}:${I18n.Locale().id}`,
                    () =>
                        getView().stage(services, v, props.path, file, active, (index) => {
                            if (status.kind === "open") {
                                Office.SetSheet(status.document, index);
                                changed.Fire();
                            }
                        })
                );
            },
        });
    }

    viewer("document", "Word", "docx");
    viewer("spreadsheet", "Excel", "xlsx");
    viewer("presentation", "PowerPoint", "pptx");

    ctx.Disposing.Connect(() => {
        if (state != null) {
            dispatch({ type: "disposed" });
        }
    });
});
