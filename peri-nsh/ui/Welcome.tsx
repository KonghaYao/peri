import { Text, View } from "nsh";
import { autoConnect, connectError, connecting, web } from "../api";
import { compact, phone, show, storageError, unreadable } from "../store";
import { dateLabel, preview, previewWorkspace } from "../domain";
import { Btn, Icon, gray, ink, line, muted, paper, row } from "./controls";

const sample = previewWorkspace();
const sampleProject = sample.projects.find((p) => p.id === sample.project);
const sampleThreads = sample.threads
  .filter((t) => t.project === sample.project)
  .sort((a, b) => b.updated - a.updated);
const sampleSources = sample.sources.filter((s) => s.project === sample.project);

function MiniSidebar() {
  return (
    <View
      style={{
        width: compact() ? 150 : 210,
        backgroundColor: paper,
        borderRightWidth: 1,
        borderColor: "#f0f0f0",
        paddingHorizontal: 8,
        paddingVertical: 10,
        gap: 5,
      }}
    >
      <Text style={{ fontSize: 13, fontWeight: 650, color: "#090909", marginBottom: 2 }}>Peri</Text>
      <Each
        of={[
          { label: "dot", icon: "dot" },
          { label: "资料空间", icon: "files" },
          { label: "MCP 服务器", icon: "plug" },
          { label: "更多", icon: "layout-grid" },
        ] as const}
      >
        {(item) => (
          <View style={{ ...row, gap: 6, height: 22 }}>
            <Icon name={item().icon} size={12} color={muted} />
            <Text style={{ fontSize: 11.5, color: "#505050" }}>{item().label}</Text>
          </View>
        )}
      </Each>
      <Text style={{ fontSize: 10.5, color: muted, marginTop: 5 }}>最近</Text>
      <Each of={sampleThreads.slice(0, compact() ? 2 : 4)} key={(t) => t.id}>
        {(t) => (
          <Text style={{ fontSize: 11, color: "#454545", numberOfLines: 1, paddingLeft: 2 }}>{t().title}</Text>
        )}
      </Each>
      <Text style={{ fontSize: 10.5, color: muted, marginTop: 5 }}>项目</Text>
      <Each of={sample.projects} key={(p) => p.id}>
        {(p) => (
          <View style={{ ...row, gap: 6, height: 22 }}>
            <Icon name={p().id === sample.project ? "folder-open" : "folder"} size={13} color={ink} />
            <Text style={{ fontSize: 11.5, color: ink, numberOfLines: 1 }}>{p().title}</Text>
          </View>
        )}
      </Each>
    </View>
  );
}

function MiniWorkbench() {
  return (
    <View
      style={{
        backgroundColor: paper,
        borderWidth: 1,
        borderColor: "#2e2e2e",
        borderRadius: 16,
        overflow: "hidden",
        minWidth: 0,
        pointerEvents: "none",
      }}
    >
      <View style={{ ...row, height: 34, paddingHorizontal: 12, borderBottomWidth: 1, borderColor: line, minWidth: 0 }}>
        <View style={{ ...row, gap: 7, flex: 1, minWidth: 0 }}>
          <Icon name="folder-closed" size={15} stroke={1.65} />
          <Text style={{ fontSize: 15.5, fontWeight: 570, color: ink, numberOfLines: 1, flexShrink: 1 }}>
            {sampleProject?.title}
          </Text>
        </View>
        <View style={{ ...row, gap: 5 }}>
          <Icon name="upload" size={13} color={gray} />
          <Icon name="ellipsis" size={14} color={ink} />
        </View>
      </View>
      <View style={{ flexDirection: compact() ? "column" : "row", minWidth: 0 }}>
        {!phone() && <MiniSidebar />}
        <View style={{ flex: 1, minWidth: 0, padding: compact() ? 10 : 14, gap: 9 }}>
          <View
            style={{
              borderWidth: 1,
              borderColor: "#e6e6e6",
              borderRadius: 13,
              paddingHorizontal: 11,
              paddingTop: 9,
              paddingBottom: 7,
              backgroundColor: "#ffffff",
              gap: 7,
              minWidth: 0,
            }}
          >
            <Text style={{ fontSize: 11.5, color: "#3c3c3c", numberOfLines: 2, width: "100%" }}>
              https://github.com/KonghaYao/peri　请你使用 nsh 框架，给 peri 做一个客户端…
            </Text>
            <View style={{ ...row, gap: 8, minWidth: 0 }}>
              <Icon name="plus" size={13} color={ink} />
              <View style={{ flex: 1 }} />
              <Text style={{ fontSize: 10.5, color: gray, numberOfLines: 1, flexShrink: 1 }}>
                模型 · 思考力度
              </Text>
              <View
                style={{
                  width: 20,
                  height: 20,
                  borderRadius: 10,
                  backgroundColor: ink,
                  alignItems: "center",
                  justifyContent: "center",
                }}
              >
                <Icon name="arrow-up" size={12} color="#ffffff" stroke={2} />
              </View>
            </View>
          </View>
          <View style={{ ...row, gap: 14 }}>
            <Text style={{ fontSize: 11.5, fontWeight: 550, color: ink }}>聊天</Text>
            <Text style={{ fontSize: 11.5, color: muted }}>来源</Text>
          </View>
          <Each of={sampleThreads.slice(0, 3)} key={(t) => t.id}>
            {(t) => (
              <View style={{ gap: 2, paddingVertical: 5, borderBottomWidth: 1, borderColor: line, minWidth: 0 }}>
                <View style={{ ...row, gap: 6, minWidth: 0 }}>
                  <Text style={{ flex: 1, fontSize: 11.5, fontWeight: 550, color: "#101010" }}>{t().title}</Text>
                  <Text style={{ fontSize: 10, color: muted }}>{dateLabel(t().updated)}</Text>
                </View>
                <Text style={{ fontSize: 10.5, color: "#666666", numberOfLines: 1 }}>{preview(t())}</Text>
              </View>
            )}
          </Each>
          <View style={{ ...row, gap: 6, minWidth: 0 }}>
            <Icon name="files" size={12} color={muted} />
            <Text style={{ fontSize: 10.5, color: muted, numberOfLines: 1, flexShrink: 1 }}>
              {sampleSources.map((s) => s.title).join(" · ")}
            </Text>
          </View>
        </View>
      </View>
    </View>
  );
}

export function Welcome() {
  const error = () => connectError() || storageError();
  const busy = () => connecting() || (web && !error());
  return (
    <View
      style={{
        flex: 1,
        backgroundColor: "#121212",
        alignItems: "center",
        justifyContent: "center",
        padding: phone() ? 12 : 24,
      }}
    >
      <View
        style={{
          width: "100%",
          minWidth: 0,
          maxWidth: 980,
          maxHeight: "100%",
          borderWidth: 1,
          borderColor: "#303030",
          borderRadius: 28,
          backgroundColor: "#191919",
          padding: phone() ? 15 : 24,
          gap: phone() ? 12 : 16,
          overflow: "hidden",
        }}
      >
        <View style={{ ...row, gap: 10, flexWrap: "wrap" }}>
          <Text style={{ fontSize: 25.5, fontWeight: 600, color: "#ffffff", letterSpacing: -0.3 }}>Peri</Text>
          <View
            style={{
              paddingHorizontal: 8,
              paddingVertical: 3,
              borderRadius: 20,
              borderWidth: 1,
              borderColor: "#3a3a3a",
            }}
          >
            <Text style={{ fontSize: 10.5, color: "#c9c9c9" }}>演示预览 · 非真实工作区</Text>
          </View>
          <View style={{ flex: 1 }} />
          <If when={!phone()}>
            <Text style={{ fontSize: 11.5, color: "#777777" }}>工作模式</Text>
          </If>
        </View>
        <Text style={{ fontSize: 14.5, color: "#b7b7b7", lineHeight: 22 }}>
          连接本机 Peri 后进入真实工作区。项目、聊天与资料都会保存在本机。
        </Text>
        <View style={{ ...row, gap: 10, flexWrap: "wrap" }}>
          <View
            style={{
              ...row,
              gap: 7,
              paddingHorizontal: 10,
              height: 34,
              borderRadius: 18,
              backgroundColor: busy() ? "#242424" : error() ? "#2b1b1b" : "#242424",
              borderWidth: 1,
              borderColor: busy() ? "#3a3a3a" : error() ? "#553333" : "#3a3a3a",
              flexShrink: 1,
              maxWidth: "100%",
            }}
          >
            <Icon name={error() ? "x" : connecting() ? "refresh-cw" : "plug"} size={13} color={error() ? "#ff9a8a" : "#cfcfcf"} />
            <Text style={{ fontSize: 11.5, color: error() ? "#ff9a8a" : "#cfcfcf", numberOfLines: 1, flexShrink: 1 }}>
              {connecting()
                ? "正在连接同源 Peri 服务…"
                : error()
                  ? error()
                  : "尚未连接本机 Peri"}
            </Text>
          </View>
          <If when={web}>
            <Btn
              name="重试连接"
              label={busy() ? "正在连接…" : "重试连接"}
              disabled={busy()}
              click={() => void autoConnect()}
              height={36}
              style={{ backgroundColor: "#ffffff", paddingHorizontal: 14 }}
            />
          </If>
          <If when={!web}>
            <Btn
              name="连接 Peri"
              label="连接 Peri"
              click={() => show("connect")}
              height={36}
              style={{ backgroundColor: "#ffffff", paddingHorizontal: 14 }}
            />
          </If>
          <If when={unreadable() !== null}>
            <Btn
              name="导出未读取的记录"
              label="导出未读取的记录"
              click={() => show("storage")}
              height={36}
              color={ink}
              style={{ backgroundColor: "#e8e8e8", paddingHorizontal: 14 }}
            />
          </If>
        </View>
        <View style={{ flexShrink: 1, minHeight: 0, minWidth: 0, overflow: "hidden" }}>
          <MiniWorkbench />
        </View>
        <Text style={{ fontSize: 10.5, color: "#777777", lineHeight: 17 }}>
          下方为静态演示，用来预览工作模式。它不会写入本地存储，也不会冒充连接成功。
        </Text>
      </View>
    </View>
  );
}
