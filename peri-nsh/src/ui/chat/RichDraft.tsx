import { signal, Text, View, type InputRef } from "nsh";
import { Input } from "nsh/base";
import { addFiles } from "../../workspace/sources";
import { browse } from "../../client/system";
import { draft } from "../../state/drafts";
import { fail, phone, tell } from "../../state/shell";
import { Icon, accent, hover, ink, muted, row } from "../shared/controls";

// Keep one native editor mounted throughout composition and link preview.
// Replacing it with a read-only paragraph on blur drops selection and undo.
export function RichDraft(p: {
  home?: boolean;
  register: (ref: InputRef) => void;
  focus: (active: boolean) => void;
  composing: (active: boolean) => void;
  change: (text: string) => void;
  submit: () => void;
}) {
  const h = signal(0);
  const editing = signal(false);
  const height = () => Math.min(p.home ? 204 : 164, Math.max(p.home && !phone() ? 52 : 36, h() + 2));
  const link = () => {
    const text = draft().text;
    if (editing() || text.length > 1024) return "";
    return text.match(/https?:\/\/[^\s，。？！；、（）【】「」《》<>"]+/i)?.[0].replace(/[.,;:!?]+$/, "") ?? "";
  };
  function focus(active: boolean) {
    editing.set(active);
    p.focus(active);
  }
  return (
    <View style={{ gap: 6, marginHorizontal: 10 }}>
      <Input
        multiline
        value={draft().text}
        placeholder={phone() ? "发消息给 Peri" : "发消息给 Peri，输入 / 查看命令，@ 引用资料"}
        ref={(ref) => p.register(ref)}
        accessibilityLabel="消息"
        style={{
          height: height(), fontSize: 16, color: ink, lineHeight: 25, padding: 0,
          textAlignVertical: "top", placeholderColor: muted,
        }}
        pasteMaxSize={1048576}
        onPaste={(e) => {
          if (e.files.length) void addFiles(true, e.files).catch(fail);
          if (e.tooLarge.length) tell("单个附件最大 1 MiB");
        }}
        onChange={(e) => p.change(e.value)}
        onBlur={() => focus(false)}
        onFocus={() => focus(true)}
        onCompositionChange={(e) => p.composing(e.composing)}
        onContentSizeChange={({ size }) => h.set(size.height)}
        submitBehavior="submit"
        onSubmit={() => p.submit()}
      />
      <If when={link()}>
        <View role="button" accessibilityLabel="打开草稿链接" class={hover}
          style={{ ...row, gap: 5, paddingVertical: 4, alignSelf: "flex-start" }}
          onPress={() => void browse(link()).catch(fail)}>
          <Icon name="external-link" color={accent} size={13} />
          <Text style={{ color: accent, fontSize: 13, flexShrink: 1, numberOfLines: 1 }}>{link()}</Text>
        </View>
      </If>
    </View>
  );
}
