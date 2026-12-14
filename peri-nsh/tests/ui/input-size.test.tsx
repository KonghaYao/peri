import { expect, test } from "nsh/test";
import { fixture, openWeb, sent, storageOf } from "./helpers";

test("附件转义后超过 Mini 的条目限额，保留草稿且不新建会话", async () => {
  const w = fixture();
  w.sources.push({ id: "quotes", project: "super", kind: "file", title: "quotes.txt", body: '"'.repeat(270000) });
  w.drafts["p:super"] = { text: "检查引用", sources: ["quotes"] };
  const app = await openWeb({ storage: storageOf(w) });
  await app.press("发送");
  await app.waitFor("消息和附件编码后超过 1 MiB，请精简后发送");
  expect(sent(app, "prepare")).toHaveLength(0);
  expect(sent(app, "send")).toHaveLength(0);
  expect(app.value("消息")).toBe("检查引用");
  expect(app.texts().join(" ")).toContain("quotes.txt");
});
