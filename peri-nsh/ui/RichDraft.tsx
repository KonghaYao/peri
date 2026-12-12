import { Text, View } from "nsh";
import { browse } from "../actions";
import { fail, phone } from "../store";
import { Icon, ink } from "./controls";

const linkColor = "#1d68b9";
const matcher = /(https?:\/\/[^\s，。？！；、（）【】「」《》<>"]+)/gi;
export const hasLink = (s: string) => /https?:\/\/[^\s]/i.test(s);
export const draftFont = () => (phone() ? 16 : 17.55);

export function RichDraft(p: { text: string; edit: () => void }) {
  return (
    <View
      onPress={p.edit}
      role="button"
      accessibilityLabel="编辑消息"
      style={{ cursor: "text", minHeight: phone() ? 50 : 84 }}
    >
      <Text style={{ fontSize: draftFont(), lineHeight: 29, color: ink }}>
        {p.text.split(matcher).map((part, index) => {
          if (index % 2 === 0) return <Text>{part}</Text>;
          const url = part.replace(/[.,;:!?]+$/, "");
          const isRepo = /^https?:\/\/(www\.)?github\.com\//i.test(url);
          return (
            <Text
              style={{ color: linkColor, fontWeight: 500, letterSpacing: 0.22 }}
              onPress={() => void browse(url).catch(fail)}
            >
              <View
                style={{
                  width: 17,
                  height: 16,
                  verticalAlign: "middle",
                  justifyContent: "center",
                  alignItems: "center",
                }}
              >
                <Icon name={isRepo ? "repo" : "globe"} color={linkColor} size={15.7} stroke={1.9} />
              </View>
              {" " + url}
              <Text style={{ color: ink }}>{part.slice(url.length)}</Text>
            </Text>
          );
        })}
      </Text>
    </View>
  );
}
