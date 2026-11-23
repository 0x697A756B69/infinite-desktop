// The infinite-desktop daemon's hands in KWin: asks `infinite-desktop
// kwin-bridge` for requests over D-Bus, does them, answers each; reports the
// changes to the windows; draws the zoomed-out view, KWin having no protocol
// for a client to capture windows.
import QtQuick
import QtQuick.Window as QW
import org.kde.kwin

Item {
    id: root

    readonly property string bridge: "org.infinitedesktop.KWin"

    // asks again as soon as it answers; every second while there is no bridge
    DBusCall {
        id: next
        service: root.bridge; path: "/"; dbusInterface: root.bridge; method: "Next"
        onFinished: (values) => {
            for (const [id, request] of JSON.parse(values[0])) {
                let reply;
                try {
                    reply = root.handle(request) ?? {};
                } catch (e) {
                    reply = { error: String(e) };
                }
                answer.arguments = [String(id), JSON.stringify(reply)];
                answer.call();
            }
            call();
        }
        onFailed: (error, message) => { console.log("infinite-desktop: no bridge:", message); retry.start(); }
    }
    Timer { id: retry; interval: 1000; onTriggered: next.call() }
    DBusCall { id: answer; service: root.bridge; path: "/"; dbusInterface: root.bridge; method: "Reply" }
    DBusCall { id: changed; service: root.bridge; path: "/"; dbusInterface: root.bridge; method: "Changed" }

    function report() {
        changed.arguments = [JSON.stringify(windows())];
        changed.call();
    }

    // the windows of the canvas: no panels, desktop, popups or zoomed-out view
    function canvas(w) {
        return (w.normalWindow || w.dialog) && !w.skipTaskbar
            && !(w.resourceClass === "" && w.caption === zoom.title);
    }

    function byId(id) {
        const w = Workspace.stackingOrder.find(w => String(w.internalId) === id);
        if (!w) throw "no window " + id;
        return w;
    }

    // from the top of the stack down, as labwc lists them
    function windows() {
        return Workspace.stackingOrder.filter(canvas).reverse().map(w => {
            const g = w.frameGeometry;
            return {
                id: String(w.internalId),
                x: g.x, y: g.y, w: g.width, h: g.height,
                app_id: w.resourceClass, title: w.caption,
                workspace: w.onAllDesktops || w.desktops.length === 0 ? "" : w.desktops[0].id,
                omnipresent: w.onAllDesktops,
                parent: w.transient && w.transientFor ? String(w.transientFor.internalId) : "",
                floating: !w.tile,
                fullscreen: w.fullScreen,
                minimized: w.minimized,
                focused: Workspace.activeWindow === w,
            };
        });
    }

    function state() {
        return {
            workspace: Workspace.currentDesktop.id,
            outputs: Workspace.screens.map(s => {
                const g = s.geometry;
                const usable = Workspace.clientArea(KWin.MaximizeArea, s, Workspace.currentDesktop);
                return {
                    x: g.x, y: g.y, w: g.width, h: g.height,
                    usable: { w: usable.width },
                    focused: s === Workspace.activeScreen,
                };
            }),
        };
    }

    function leaves(tile) {
        if (tile.tiles.length === 0) return [tile];
        let all = []; // a list from KWin has no flatMap
        for (let i = 0; i < tile.tiles.length; i++) all = all.concat(leaves(tile.tiles[i]));
        return all;
    }

    // into the tile of the active screen with the fewest windows, the first one on a tie
    function tile(w) {
        const all = leaves(Workspace.tilingForScreen(Workspace.activeScreen).rootTile);
        w.tile = all.reduce((best, t) => t.windows.length < best.windows.length ? t : best);
    }

    // sizes just asked of windows, by id: KWin would give back the old size
    // of a window that has not taken the new one yet, which the move then
    // asks again; kept a second, for a window that never takes it
    property var sizing: ({})

    function moveTo(w, x, y) {
        const g = w.frameGeometry;
        const s = sizing[String(w.internalId)];
        const fresh = s && Date.now() - s.since < 1000;
        w.frameGeometry = Qt.rect(x, y, fresh ? s.w : g.width, fresh ? s.h : g.height);
    }

    function handle(r) {
        switch (r.op) {
        case "windows": return windows();
        case "state": return state();
        case "move": return moveTo(byId(r.id), r.x, r.y);
        case "moveby": {
            const w = byId(r.id);
            const g = w.frameGeometry;
            return moveTo(w, g.x + r.dx, g.y + r.dy);
        }
        case "resizeby": {
            const w = Workspace.activeWindow;
            if (!w) return;
            const g = w.frameGeometry;
            w.frameGeometry = Qt.rect(g.x, g.y, g.width + r.dw, g.height + r.dh);
            return;
        }
        case "focus": {
            const w = byId(r.id);
            w.minimized = false;
            Workspace.activeWindow = w;
            return;
        }
        case "size": {
            const w = byId(r.id);
            const g = w.frameGeometry;
            sizing[r.id] = { w: r.w, h: r.h, since: Date.now() };
            w.frameGeometry = Qt.rect(g.x, g.y, r.w, r.h);
            return;
        }
        case "tile": return tile(byId(r.id));
        case "float": byId(r.id).tile = null; return;
        case "swap": {
            const a = byId(r.a), b = byId(r.b);
            const ta = a.tile, tb = b.tile;
            a.tile = tb;
            b.tile = ta;
            return;
        }
        case "zoom": return zoom.open(r.ids);
        case "frame": return zoom.frame(r.scale, r.dx, r.dy);
        case "unzoom": return zoom.close();
        default: throw "unknown op " + r.op;
        }
    }

    // a change the daemon minds: not the moves, the pan makes too many
    function watch(w) {
        if (!canvas(w)) return;
        for (const signal of [w.minimizedChanged, w.fullScreenChanged, w.tileChanged, w.desktopsChanged])
            signal.connect(() => Qt.callLater(report));
    }

    Connections {
        target: Workspace
        function onWindowAdded(w) { root.watch(w); Qt.callLater(root.report); }
        function onWindowRemoved(w) { Qt.callLater(root.report); }
        function onCurrentDesktopChanged() { Qt.callLater(root.report); }
    }

    // the zoomed-out view of the active screen: the wallpaper, then the
    // windows given, from the bottom up, scaled around the screen's center
    QW.Window {
        id: zoom
        title: "infinite-desktop zoom"
        flags: Qt.BypassWindowManagerHint | Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint
        color: "black"
        visible: false

        property var shots: [] // {window, x, y, w, h}, on the screen
        property real scale: 1
        property real panX: 0 // since the view opened
        property real panY: 0

        function open(ids) {
            const s = Workspace.activeScreen;
            const g = s.geometry;
            x = g.x; y = g.y; width = g.width; height = g.height;
            background.outputName = s.name;
            shots = ids.map(id => {
                const w = root.byId(id);
                const f = w.frameGeometry;
                return { window: w, x: f.x - g.x, y: f.y - g.y, w: f.width, h: f.height };
            });
            scale = 1;
            panX = 0;
            panY = 0;
            show();
            raise();
        }

        function frame(s, dx, dy) {
            scale = s;
            panX += dx;
            panY += dy;
        }

        function close() {
            hide();
            shots = [];
        }

        DesktopBackground {
            id: background
            anchors.fill: parent
            activity: Workspace.currentActivity
            desktop: Workspace.currentDesktop
            outputName: Workspace.activeScreen.name
        }

        Repeater {
            model: zoom.shots
            WindowThumbnail {
                required property var modelData
                wId: modelData.window.internalId
                x: zoom.width / 2 + (modelData.x + zoom.panX - zoom.width / 2) * zoom.scale
                y: zoom.height / 2 + (modelData.y + zoom.panY - zoom.height / 2) * zoom.scale
                width: modelData.w * zoom.scale
                height: modelData.h * zoom.scale
            }
        }
    }

    Component.onCompleted: {
        Workspace.stackingOrder.forEach(watch);
        next.call();
    }
}
