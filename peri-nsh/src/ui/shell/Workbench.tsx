import { untracked, View, Text, keymap } from "nsh";
import { observe, activeThread, collapsed, current, ready, storageError } from "../../state/workspace";
import { compact, drawer, panel, show, close, toast } from "../../state/shell";
import { restorePort } from "../../state/connection";
import { threads } from "../../state/sessions";
import { openThread } from "../../chat/navigation";
import { Btn, tint, paper, row, fill, maxWidth, ink } from "../shared/controls";
import { Sidebar, Topbar, shortcut, dismissSidebarDrag } from "../sidebar/Sidebar";
import { Project } from "../workspace/Project";
import { dismissComposerMenu } from "../chat/Composer";
import { ThreadView, dismissThreadSearch } from "../chat/Thread";
import { Welcome } from "../connection/Welcome";
import { Dialog, dismiss } from "./Dialog";
import { autoConnect, web } from "../../client/api";
import { ask, stop } from "../../chat/turn";

export function Workbench() {
  untracked(() => {
    observe();
    void restorePort().catch((e) => {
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
            <ThreadView />
            <Project />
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
