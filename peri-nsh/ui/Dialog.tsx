import { PluginSettings } from "./PluginSettings";
import { LocalData } from "./Data";
import { Scroll, Text, View, windowSize } from "nsh";
import { toast, close, panel, phone, type Sheet } from "../store";
import { ask, reply } from "../turn";
import { Btn, ink, row } from "./controls";
import { Explain, Rule } from "./form";
import { Add, Files, Note, SourceView } from "./Sources";
import { Dialog as Modal } from "nsh/base";
import { Sync, Fork, Restore, Approval, Connect, Desktop, Models, Plugins } from "./Connection";
import { Voice } from "./Voice";
import {
  Archive,
  Delete,
  Dot,
  History,
  More,
  Profile,
  ProjectForm,
  ProjectMenu,
  Search,
  Share,
  ThreadPanel,
} from "./WorkspacePanels";
function Help() {
  return (
    <View>
      <Explain>Ctrl / ⌘ + K　搜索聊天</Explain>
      <Explain>Enter　发送消息</Explain>
      <Explain>Shift + Enter　插入换行</Explain>
      <Explain>Esc　关闭弹窗或侧栏</Explain>
      <Rule />
      <Explain>
        左上角 Peri
        可切换连接。项目将本机聊天和来源分组，只有明确选中的文件与来源才会附在消息中。发送前请检查内容。
      </Explain>
      <Explain>Peri 0.1 · Native Shell 0.9.0</Explain>
    </View>
  );
}
const sheets = {
  pluginSettings: ["管理已安装插件", PluginSettings],
  manage: ["管理项目来源", Files],
  collect: ["从资料空间添加", Files],
  sync: ["更新本地聊天", Sync],
  storage: ["本地数据", LocalData],
  fork: ["从历史继续", Fork],
  restore: ["恢复输入", Restore],
  profile: ["个人设置", Profile],
  connect: ["连接 Peri", Connect],
  search: ["搜索", Search],
  project: ["新建项目", ProjectForm],
  settings: ["项目设置", ProjectForm],
  more: ["更多", More],
  share: ["分享", Share],
  files: ["选择文件和来源", Files],
  plugins: ["插件", Plugins],
  add: ["添加", Add],
  model: ["模型与思考力度", Models],
  options: ["项目选项", ProjectMenu],
  source: ["来源详情", SourceView],
  note: ["编辑来源", Note],
  voice: ["语音输入", Voice],
  desktop: ["打开桌面应用", Desktop],
  archive: ["已归档", Archive],
  thread: ["聊天选项", ThreadPanel],
  dot: ["dot · 任务助手", Dot],
  help: ["快捷键与帮助", Help],
  delete: ["移除项目", Delete],
  libraries: ["资料空间", Files],
  history: ["Peri 会话", History],
  permission: ["Peri 请求你的授权", Approval],
} as const;
export function dismiss() {
  if (ask()) void reply(null);
  else close();
}
function Card(p: { which: Exclude<Sheet, ""> | "permission" }) {
  const [title, Body] = sheets[p.which];
  const hidden = () => p.which !== "permission" && !!ask();
  return (
    <View
      accessibilityElementsHidden={hidden()}
      style={{
        display: hidden() ? "none" : undefined,
        width: "100%",
        maxWidth: p.which === "search" ? 610 : 476,
        maxHeight: windowSize().height - 48,
        backgroundColor: "#ffffff",
        borderRadius: 23,
        padding: 12,
        boxShadow: "0px 16px 60px #00000024",
      }}
    >
      <View style={{ ...row, height: 46, paddingLeft: 12, paddingRight: 3, marginBottom: 4 }}>
        <Text style={{ flex: 1, color: ink, fontSize: 20, fontWeight: 600 }}>{title}</Text>
        <Btn name="关闭" icon="x" click={dismiss} size={20} />
      </View>
      <Scroll style={{ flexShrink: 1 }} contentStyle={{ paddingBottom: 9 }}>
        <Body />
      </Scroll>
    </View>
  );
}
export function Dialog() {
  return (
    <Modal
      open
      animation="none"
      role={ask() ? "alertdialog" : "dialog"}
      accessibilityLabel={sheets[ask() ? "permission" : panel() || "more"][0]}
      onOpenChange={(e) => {
        if (!e.open) dismiss();
      }}
      backdropStyle={{ backgroundColor: "#10121645" }}
      style={{ flex: 1, alignItems: "center", justifyContent: "center", padding: phone() ? 12 : 24 }}
    >
      <View style={{ width: "100%", alignItems: "center", justifyContent: "center" }}>
        <Each of={panel() ? [panel() as Exclude<Sheet, "">] : []}>{(which) => <Card which={which()} />}</Each>
        <Each of={ask() ? [ask()!.requestId] : []}>{() => <Card which="permission" />}</Each>
      </View>
      <If when={toast()}>
        <View
          style={{
            position: "absolute",
            bottom: 12,
            backgroundColor: ink,
            borderRadius: 12,
            padding: 12,
            maxWidth: "90%",
            pointerEvents: "none",
          }}
        >
          <Text style={{ fontSize: 14, color: "#ffffff", numberOfLines: 3 }}>{toast()}</Text>
        </View>
      </If>
    </Modal>
  );
}
