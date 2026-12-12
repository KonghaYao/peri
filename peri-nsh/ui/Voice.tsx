import { View, signal, cleanup } from "nsh";
import { close, draft, edit } from "../store";
import { Action, Explain, Field, Primary } from "./form";
type Recognition = {
  lang: string;
  interimResults: boolean;
  continuous: boolean;
  start: () => void;
  abort: () => void;
  stop: () => void;
  onresult: (e: { results: ArrayLike<{ 0: { transcript: string } }> }) => void;
  onerror: (e: { error: string }) => void;
  onend: () => void;
};
type VoiceHost = {
  SpeechRecognition?: new () => Recognition;
  webkitSpeechRecognition?: new () => Recognition;
};
export function Voice() {
  const host = globalThis as unknown as VoiceHost;
  const Engine = host.SpeechRecognition ?? host.webkitSpeechRecognition;
  const value = signal(""),
    recording = signal(false),
    stopping = signal(false),
    error = signal("");
  let speech: Recognition | undefined;
  function finish() {
    speech = undefined;
    recording.set(false);
    stopping.set(false);
  }
  function cancel() {
    const r = speech;
    finish();
    try {
      r?.abort();
    } catch (e) {
      error.set(String(e));
    }
  }
  function toggle() {
    if (!Engine || stopping()) return;
    try {
      if (recording()) {
        stopping.set(true);
        speech?.stop();
        return;
      }
      const r = (speech = new Engine());
      const previous = value();
      r.lang = "zh-CN";
      r.interimResults = true;
      r.continuous = false;
      r.onresult = (e) => {
        if (speech !== r) return;
        const captured = Array.from(e.results)
          .map((result) => result[0].transcript)
          .join("");
        value.set(previous + captured);
      };
      r.onend = () => {
        if (speech === r) finish();
      };
      r.onerror = (e) => {
        if (speech !== r) return;
        finish();
        error.set("语音识别未完成 · " + e.error + "。请检查麦克风权限或改用系统听写。");
      };
      error.set("");
      recording.set(true);
      r.start();
    } catch (e) {
      cancel();
      error.set(String(e));
    }
  }
  cleanup(cancel);
  return (
    <View>
      <If
        when={!!Engine}
        else={
          <Explain>
            此环境没有可用的语音识别接口。请使用系统听写在下方输入，或改用支持语音识别的浏览器。
          </Explain>
        }
      >
        <Explain>点击后请求麦克风权限。浏览器可能将音频发送至其语音识别服务。确认后才会插入草稿。</Explain>
        <Action
          label={stopping() ? "正在停止…" : recording() ? "停止听写" : "开始中文听写"}
          disabled={stopping()}
          icon={recording() ? "square" : "mic"}
          on={toggle}
        />
      </If>
      <If when={error()}>
        <Explain>{error()}</Explain>
      </If>
      <Field
        label="听写结果"
        multiline
        value={value()}
        set={(v) => {
          if (recording()) cancel();
          value.set(v);
        }}
        placeholder="在这里确认文字"
      />
      <Primary
        label="插入草稿"
        disabled={!value().trim() || recording()}
        on={() => {
          edit({ text: draft().text + value() });
          close();
        }}
      />
    </View>
  );
}
