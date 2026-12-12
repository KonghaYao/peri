import { untracked, mount, View, Text, keymap } from "nsh";
import { Window } from "nsh/desktop";
import {
  observe,
  openThread,
  activeThread,
  data,
  collapsed,
  compact,
  drawer,
  panel,
  current,
  show,
  close,
  work,
  start,
  ready,
  toast,
  storageError,
} from "./store";
import { Btn, paper, row, fill, maxWidth, ink } from "./ui/controls";
import { Sidebar, Topbar } from "./ui/Sidebar";
import { Project } from "./ui/Project";
import { Chat } from "./ui/Chat";
import { Dialog, dismiss } from "./ui/Dialog";
import { ask, stop } from "./turn";
function App() {
  untracked(() => {
    observe();
    void start().catch((e) => {
      storageError.set(String(e));
      show("storage");
    });
  });
  keymap.bind(
    "mod+k",
    () => {
      if (ready() && !ask() && !panel()) show("search");
    },
    { when: "always" },
  );
  keymap.bind("escape", dismiss, { when: "always" });
  return (
    <View style={{ flex: 1, backgroundColor: paper }}>
      <If when={ready()}>
        <View style={{ flex: 1, ...row }}>
          <If when={!compact() && !collapsed()}>
            <Sidebar />
          </If>
          <View style={{ flex: 1, height: "100%" }}>
            <Topbar />
            <If when={activeThread() && activeThread() !== current()}>
              <View
                style={{
                  ...row,
                  ...maxWidth,
                  backgroundColor: "#eef4fc",
                  paddingHorizontal: 10,
                  borderRadius: 12,
                }}
              >
                <Btn
                  name="返回运行中的聊天"
                  label={"生成中 · " + (data().threads.find((t) => t.id === activeThread())?.title || "Peri")}
                  click={() => openThread(activeThread())}
                  style={{ flex: 1 }}
                />
                <Btn name="停止生成" icon="square" size={15} click={stop} />
              </View>
            </If>
            <If when={work() && !current()} else={<Chat />}>
              <Project />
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
      <If when={panel() || ask()}>
        <Dialog />
      </If>
      <If when={!ready() && !panel()}>
        <View class="flex-1 items-center justify-center">
          <Btn
            name="查看本地数据"
            label={storageError() ? "查看本地数据" : "正在打开工作区…"}
            click={() => show("storage")}
          />
        </View>
      </If>
      <If when={!panel() && (toast() || storageError())}>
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
          <Text style={{ color: "white", fontSize: 14 }}>{toast() || storageError()}</Text>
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
