import { computed, Scroll, Text, View, signal, type InputRef, keymap } from "nsh";
import { Input } from "nsh/base";
import {
  adding,
  drawer,
  selectedPluginIds,
  draft,
  edit,
  attached,
  options,
  phone,
  plugins,
  show,
  tell,
  toggleEntry,
  activeThread,
  current,
  fail,
} from "../store";
import { Btn, Chip, gray, ink, row } from "./controls";
import { send, stop, preparing, cancelPreparation } from "../turn";
import { addFiles } from "../actions";
import { RichDraft, draftFont, hasLink } from "./RichDraft";
let field: InputRef | undefined;
export function focusDraft() {
  field?.focus();
}
export function Composer(p: { home?: boolean }) {
  const h = signal(0);
  const editing = signal(false);
  const composing = signal(false);
  const running = () => !!activeThread() && activeThread() === current();
  const model = () =>
    options().models.find((m) => m.id === options().model)?.name || options().model || "Peri 默认";
  const effort = () => options().efforts.find((m) => m.id === options().effort)?.name || options().effort;
  const selected = computed(() =>
    selectedPluginIds().map((id) => ({ id, name: plugins().find((pl) => pl.id === id)?.name || id })),
  );
  const placeholder = () => (p.home ? "给项目发送消息" : "发消息给 Peri");
  const rich = () => !editing() && draft().text.length < 280 && hasLink(draft().text) && !phone();
  const submit = () => {
    if (!drawer() && !composing()) void send().catch(fail);
  };
  const begin = () => {
    editing.set(true);
    setTimeout(focusDraft, 15);
  };
  const height = () => Math.min(p.home ? 224 : 170, Math.max(p.home && !phone() ? 84 : 50, h() + 3));
  keymap.bind("mod+enter", submit, { when: "always" });
  return (
    <View style={{ width: "100%" }}>
      <View
        style={{
          borderRadius: phone() ? 24 : 29,
          backgroundColor: "#ffffff",
          borderWidth: 1,
          borderColor: "#eaeaea",
          boxShadow: "0px 3px 11px #00000008, 0px 10px 58px #00000006",
          paddingTop: phone() ? 14 : 17,
          paddingBottom: 9,
          paddingHorizontal: 9,
          zIndex: 1,
        }}
      >
        <If when={attached().length + selected().length > 0}>
          <Scroll
            horizontal
            scrollbar={false}
            style={{ height: 40 }}
            contentStyle={{ ...row, gap: 6, paddingHorizontal: 8 }}
          >
            <Each of={attached()} key={(s) => s.id}>
              {(s) => <Chip label={s().title} icon="x" click={() => toggleEntry("sources", s().id)} />}
            </Each>
            <Each of={selected()} key={(s) => s.id}>
              {(s) => (
                <Chip label={s().name} icon="x" selected click={() => toggleEntry("plugins", s().id)} />
              )}
            </Each>
          </Scroll>
        </If>
        <View style={{ marginHorizontal: phone() ? 5 : 10, marginBottom: phone() ? 10 : 17 }}>
          <If
            when={rich()}
            else={
              <Input
                multiline
                value={draft().text}
                placeholder={placeholder()}
                ref={(r) => {
                  field = r;
                }}
                accessibilityLabel="消息"
                class="text-foreground"
                style={{
                  height: height(),
                  fontSize: draftFont(),
                  color: ink,
                  lineHeight: 29,
                  padding: 0,
                  textAlignVertical: "top",
                  placeholderColor: "#939393",
                }}
                pasteMaxSize={1048576}
                onPaste={(e) => {
                  if (e.files.length) void addFiles(true, e.files).catch(fail);
                  if (e.tooLarge.length) tell("单个附件最大 1 MiB");
                }}
                onChange={(e) => edit({ text: e.value })}
                onBlur={() => editing.set(false)}
                onFocus={() => editing.set(true)}
                onCompositionChange={(e) => composing.set(e.composing)}
                onContentSizeChange={({ size }) => h.set(size.height)}
                submitBehavior="submit"
                onSubmit={submit}
              />
            }
          >
            <RichDraft text={draft().text} edit={begin} />
          </If>
        </View>
        <View style={{ ...row, height: 40, gap: phone() ? 2 : 9 }}>
          <Btn name="添加附件" icon="plus" size={25} width={39} height={39} click={() => adding(true)} />
          <View style={{ flex: 1 }} />
          <If when={preparing()}>
            <Text style={{ fontSize: 13, flexShrink: 1, numberOfLines: 1, color: gray }}>正在准备会话…</Text>
          </If>
          <Btn
            name="选择模型"
            click={() => show("model")}
            style={{ flexShrink: 1, gap: 5, paddingHorizontal: 6, marginRight: phone() ? 0 : 10 }}
          >
            <Text
              style={{
                color: ink,
                fontSize: phone() ? 14 : 17.9,
                letterSpacing: phone() ? 0 : 0.24,
                flexShrink: 1,
                numberOfLines: 1,
              }}
            >
              {model()}
            </Text>
            <If when={effort()}>
              <Text
                style={{ fontSize: phone() ? 14 : 17.9, letterSpacing: phone() ? 0 : 0.24, color: "#984ae2" }}
              >
                {effort()}
              </Text>
            </If>
          </Btn>
          <Btn name="语音输入" icon="mic" size={22} click={() => show("voice")} />
          <Btn
            name={preparing() ? "取消发送" : running() ? "停止生成" : "发送"}
            icon={running() || preparing() ? "square" : "arrow-up"}
            color="white"
            width={40}
            height={40}
            size={running() || preparing() ? 17 : 25}
            stroke={1.5}
            style={{
              backgroundColor: running() || draft().text.trim() || attached().length ? "#000000" : "#b6b6b6",
              borderRadius: 20,
            }}
            click={() => (preparing() ? cancelPreparation() : running() ? stop() : submit())}
          />
        </View>
      </View>
      <If when={p.home}>
        <View
          style={{
            ...row,
            height: 60,
            marginTop: -8,
            paddingTop: 8,
            borderBottomLeftRadius: 17,
            borderBottomRightRadius: 17,
            marginHorizontal: phone() ? 8 : 15,
            paddingHorizontal: phone() ? 3 : 8,
            backgroundColor: "#f2f2f2",
            gap: phone() ? 0 : 10,
          }}
        >
          <Btn name="文件" label="文件" icon="files" click={() => show("files")} color={gray} font={15.5} />
          <Btn
            name="项目插件"
            label="插件"
            icon="plugin"
            click={() => show("plugins")}
            color={gray}
            font={15.5}
          />
          <View style={{ flex: 1 }} />
          <Btn
            name="打开桌面应用"
            label={phone() ? undefined : "打开桌面应用"}
            icon="monitor"
            size={16}
            click={() => show("desktop")}
            color={gray}
            font={15.5}
          />
        </View>
      </If>
    </View>
  );
}
