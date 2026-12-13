import { untracked, mount, View, Text, keymap } from "nsh";
import { Window } from "nsh/desktop";
import {
  observe,
  activeThread,
  collapsed,
  compact,
  drawer,
  panel,
  current,
  show,
  close,
  start,
  ready,
  toast,
  storageError,
  threads,
} from "./store";
import { openThread } from "./history";
import { Btn, tint, paper, row, fill, maxWidth, ink } from "./ui/controls";
import { Sidebar, Topbar, shortcut, dismissSidebarDrag } from "./ui/Sidebar";
import { Project } from "./ui/Project";
import { dismissComposerMenu } from "./ui/Composer";
import { ThreadView, dismissThreadSearch } from "./ui/Thread";
import { Welcome } from "./ui/Welcome";
import { Dialog, dismiss } from "./ui/Dialog";
import { autoConnect, web } from "./api";
import { ask, stop } from "./turn";
function App() {
  untracked(() => {
    observe();
    void start().catch((e) => {
      storageError.set(String(e));
      show("storage");
    });
    if (web) void autoConnect();
  });
  keymap.bind(
    "mod+k",
    () => {
      if (ready() && !ask() && !panel()) show("search");
    },
    { when: "always" },
  );
  keymap.bind("mod+shift+o", () => {
    if (ready() && !ask() && !panel()) shortcut();
  }, { when: "always" });
  keymap.bind("escape", () => {
    if (dismissSidebarDrag()) return;
    if (ask() || panel() || drawer()) return dismiss();
    if (dismissComposerMenu() || dismissThreadSearch()) return;
    if (activeThread() && activeThread() === current()) stop();
  }, { when: "always" });
  return (
    <View style={{ flex: 1, backgroundColor: paper }}>
      <If when={ready()}>
        <View style={{ flex: 1, ...row }}>
          <If when={!compact() && !collapsed()}>
            <Sidebar />
          </If>
          <View style={{ flex: 1, height: "100%" }}>
            <If when={collapsed() || compact()}>
              <Topbar />
            </If>
            <If when={activeThread() && activeThread() !== current()}>
              <View
                style={{
                  ...row,
                  ...maxWidth,
                  backgroundColor: tint,
                  paddingHorizontal: 10,
                  borderRadius: 12,
                }}
              >
                <Btn
                  name="返回运行中的聊天"
                  label={"生成中 · " + (threads().find((t) => t.id === activeThread())?.title || "Peri")}
                  click={() => openThread(activeThread())}
                  style={{ flex: 1 }}
                />
                <Btn name="停止生成" icon="square" size={15} click={stop} />
              </View>
            </If>
            <If when={current()} else={<Project />}>
              <ThreadView />
            </If>
          </View>
        </View>
        <If when={compact() && drawer()}>
          <View style={fill}>
            <View style={{ ...fill, backgroundColor: "#00000044" }} onPress={close} />
            <Sidebar />
          </View>
        </If>
      </If>
      <If when={!ready()}>
        <Welcome />
      </If>
      <If when={panel() || ask()}>
        <Dialog />
      </If>
      <If when={!ask() && !panel() && (toast() || storageError())}>
        <View
          onPress={() => {
            if (storageError()) show("storage");
            else toast.set("");
          }}
          style={{
            position: "absolute",
            zIndex: 25,
            maxWidth: "90%",
            bottom: 28,
            alignSelf: "center",
            backgroundColor: ink,
            paddingHorizontal: 18,
            paddingVertical: 12,
            borderRadius: 14,
          }}
        >
          <Text style={{ color: "white", fontSize: 13 }}>{toast() || storageError()}</Text>
        </View>
      </If>
    </View>
  );
}
mount(() => (
  <Window id="main" title="Peri" defaultSize={{ width: 1365, height: 900 }}>
    {App}
  </Window>
));
