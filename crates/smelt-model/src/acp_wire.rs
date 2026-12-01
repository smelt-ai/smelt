//! 对话快照在长连接上的增量编码。
//!
//! 快照是状态，长连接上原来每一帧都把「从脏的那条起到末尾」整段重发，正在流式增长
//! 的那条消息每长一点就全文重发一遍，传输量随回复长度平方增长。本机 socket 看不出
//! 来，远程链路上会远远落后于生成。
//!
//! 这里让连接两端各持一份 [`FrameMirror`]：发送方的那份记着「对方手里有什么」，接收方
//! 的那份就是手里那份。条目镜像两边用同一个 [`EntryMirror::apply`] 演进，不会漂移。发送方只发
//! 变化，条目和快照头都一样：按序列化后的 JSON 求公共前缀，只发「保留前几个字节 + 新
//! 的尾巴」。正文、工具输出、子代理记录在哪里增长都是同一个机制，整条替换就是保留 0
//! 字节；快照头逐字段比，没变的字段不发。
//!
//! 线路上只有两种帧：整段帧（附着时的首帧、`Refresh` 之后的帧，形状就是完整的快照帧），
//! 两端用 [`FrameMirror::full`] 重建镜像；增量帧 `{"delta": FrameDelta}`，接收方还原出
//! 完整帧的 JSON 文本，跟整段帧一样按类型解析一次。镜像本来就存着 JSON 文本，还原时
//! 直接拼，不经过中间的 JSON 树；发送方只推进镜像，不解析条目。镜像对不上增量帧时
//! （例如守护交接后接手的读端）这一帧作废，等下一份整段帧。

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::acp_chat::AcpEntry;

/// 一条消息的变化：保留旧 JSON 的前 `keep` 个字节，接上 `tail`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryPatch {
    pub index: usize,
    pub keep: usize,
    pub tail: String,
}

/// 相对这条连接上一帧的条目变化。`[from, end)` 里没出现在 `patches` 的条目没变；
/// `end` 之后的条目已删除。应用后双方都丢掉 `keep_from` 之前的镜像。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntriesDelta {
    pub from: usize,
    pub end: usize,
    pub keep_from: usize,
    pub patches: Vec<EntryPatch>,
}

/// 镜像跟不上增量帧：缺了它要改的条目。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorGap;

/// 连接一端持有的条目镜像：从 `offset` 起每条消息序列化后的 JSON。
#[derive(Clone, Debug, Default)]
pub struct EntryMirror {
    offset: usize,
    json: Vec<String>,
    /// 还没收到过整段帧，或者对不上过增量帧。此时增量帧一律作废。
    synced: bool,
}

fn entry_json(entry: &AcpEntry) -> String {
    serde_json::to_string(entry).expect("ACP entry contains only serializable data")
}

/// 两段 JSON 的公共前缀，退到字符边界上，保证尾巴本身是合法的字符串。
fn common_prefix(old: &str, new: &str) -> usize {
    let mut keep = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !new.is_char_boundary(keep) {
        keep -= 1;
    }
    keep
}

impl EntryMirror {
    fn end(&self) -> usize {
        self.offset + self.json.len()
    }

    fn get(&self, index: usize) -> Option<&str> {
        index
            .checked_sub(self.offset)
            .and_then(|local| self.json.get(local))
            .map(String::as_str)
    }

    /// 整段帧：从 `offset` 起替换。和视图合并快照的规则一致：落在镜像里就截断接上，
    /// 接不上就整个换成这一段。
    pub fn splice(&mut self, offset: usize, entries: &[AcpEntry]) {
        if self.synced && offset >= self.offset && offset <= self.end() {
            self.json.truncate(offset - self.offset);
        } else {
            self.offset = offset;
            self.json.clear();
        }
        self.json.extend(entries.iter().map(entry_json));
        self.synced = true;
    }

    /// 发送方：`entries` 是从绝对下标 `base` 起的当前条目。算出 `[from, end)` 相对
    /// 镜像的变化，并把它应用到镜像上，镜像从此记着对方收到这一帧之后的样子。
    ///
    /// 对方缺的条目发送方也已经没有了（`base` 越过了镜像末尾，比如父镜像一次合并
    /// 就把前缀裁到了对方没收到的位置），增量帧表达不了，返回 [`MirrorGap`]。
    /// 镜像随之作废，调用方要改发整段帧。
    pub fn encode(
        &mut self,
        base: usize,
        entries: &[AcpEntry],
        from: usize,
        end: usize,
        keep_from: usize,
    ) -> Result<EntriesDelta, MirrorGap> {
        self.encode_with(base, entries, from, end, keep_from, |_, entry| {
            Cow::Borrowed(entry)
        })
    }

    /// 同 [`Self::encode`]，但对方收到的是按连接投影过的条目（例如大图换成引用）。
    /// `project` 拿绝对下标和原条目，只在 `[from, end)` 上调用。镜像记的是投影后的
    /// 样子，这条连接的整段帧也必须带投影后的条目，否则 keep/tail 会错位。
    pub fn encode_with<'e>(
        &mut self,
        base: usize,
        entries: &'e [AcpEntry],
        from: usize,
        end: usize,
        keep_from: usize,
        project: impl Fn(usize, &'e AcpEntry) -> Cow<'e, AcpEntry>,
    ) -> Result<EntriesDelta, MirrorGap> {
        let end = end.clamp(base, base + entries.len());
        // 对方没有的都算变化：镜像末尾之后的条目即使没被记脏也要发，不能留空洞。
        let from = if self.json.is_empty() {
            from
        } else {
            from.min(self.end())
        }
        .clamp(base, end);
        let patches = (from..end)
            .filter_map(|index| {
                let new = entry_json(&project(index, &entries[index - base]));
                let keep = match self.get(index) {
                    Some(old) if old == new => return None,
                    Some(old) => common_prefix(old, &new),
                    None => 0,
                };
                Some(EntryPatch {
                    index,
                    keep,
                    tail: new[keep..].to_string(),
                })
            })
            .collect();
        let delta = EntriesDelta {
            from,
            end,
            keep_from,
            patches,
        };
        // 发送方只要镜像跟上，不要还原出的条目。
        self.apply(&delta, |_, _| {})?;
        Ok(delta)
    }

    /// 应用一帧增量。`changed` 拿到第一个变化的下标和从它到末尾每条的 JSON，正好是
    /// 视图按下标合并要的那一段；在丢掉 `keep_from` 之前的镜像前调用。镜像缺了要改的
    /// 条目就作废，直到下一份整段帧。
    pub fn apply(
        &mut self,
        delta: &EntriesDelta,
        changed: impl FnOnce(usize, &[String]),
    ) -> Result<(), MirrorGap> {
        let result = self.apply_inner(delta, changed);
        if result.is_err() {
            self.synced = false;
        }
        result
    }

    fn apply_inner(
        &mut self,
        delta: &EntriesDelta,
        changed: impl FnOnce(usize, &[String]),
    ) -> Result<(), MirrorGap> {
        if !self.synced || delta.from > delta.end {
            return Err(MirrorGap);
        }
        let start = if self.json.is_empty() {
            delta.from
        } else {
            self.offset.min(delta.from)
        };
        let mut patches = delta.patches.iter().peekable();
        let mut json = Vec::with_capacity(delta.end.saturating_sub(start));
        let mut first_patched = None;
        for index in start..delta.end {
            let old = self.get(index);
            let patch = patches.next_if(|patch| patch.index == index);
            let next = match (patch, old) {
                (Some(patch), Some(old))
                    if patch.keep <= old.len() && old.is_char_boundary(patch.keep) =>
                {
                    format!("{}{}", &old[..patch.keep], patch.tail)
                }
                (Some(patch), None) if patch.keep == 0 => patch.tail.clone(),
                (Some(_), _) => return Err(MirrorGap),
                (None, Some(old)) => old.to_string(),
                (None, _) => return Err(MirrorGap),
            };
            if patch.is_some() {
                first_patched.get_or_insert(index);
            }
            json.push(next);
        }
        if patches.next().is_some() {
            return Err(MirrorGap);
        }
        let first = first_patched.unwrap_or(delta.end).min(
            // 镜像比这一帧长：末尾被删掉了，视图要从 `end` 截断。
            if self.end() > delta.end {
                delta.end
            } else {
                usize::MAX
            },
        );
        changed(first, &json[first.saturating_sub(start).min(json.len())..]);
        let keep_from = delta.keep_from.clamp(start, delta.end);
        self.offset = keep_from;
        self.json = json.split_off(keep_from - start);
        Ok(())
    }
}

/// 快照头里一个字段的变化：保留旧 JSON 的前 `keep` 个字节，接上 `tail`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldPatch {
    pub keep: usize,
    pub tail: String,
}

/// 相对这条连接上一帧的变化。`fields` 的键是 `live.phase`、`snapshot.turn_timings`
/// 这样的字段路径，值为 `None` 表示这个字段这一帧没有了。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameDelta {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Option<FieldPatch>>,
    pub entries: EntriesDelta,
}

/// 帧里的这两个对象按字段拆开比较，其余顶层字段整个比较。
const SPLIT_OBJECTS: [&str; 2] = ["live", "snapshot"];
/// 快照里由条目镜像管的字段，不算快照头。
const ENTRY_FIELDS: [&str; 2] = ["entries", "entries_offset"];

fn header_fields(frame: &Value) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    for (key, value) in frame.as_object().into_iter().flatten() {
        match value.as_object() {
            Some(inner) if SPLIT_OBJECTS.contains(&key.as_str()) => {
                for (field, value) in inner {
                    if key == "snapshot" && ENTRY_FIELDS.contains(&field.as_str()) {
                        continue;
                    }
                    fields.insert(format!("{key}.{field}"), value.to_string());
                }
            }
            _ => {
                fields.insert(key.clone(), value.to_string());
            }
        }
    }
    fields
}

/// 快照头各字段加上条目，拼回整段帧的 JSON 文本：`snapshot.entries` 是从 `first` 起
/// 的条目，`snapshot.entries_offset` 是 `first`。
fn frame_text(
    fields: &BTreeMap<String, String>,
    first: usize,
    entries: &[String],
) -> Result<String, MirrorGap> {
    let mut top = Vec::new();
    let mut objects: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::from([("snapshot", Vec::new())]);
    for (key, json) in fields {
        match key.split_once('.') {
            Some((outer, field)) => objects
                .entry(outer)
                .or_default()
                .push((field, json.as_str())),
            None => top.push((key.as_str(), json.as_str())),
        }
    }
    // 同一个键既是整个值又拆成了字段：拼不出合法的帧。
    if top.iter().any(|(key, _)| objects.contains_key(key)) {
        return Err(MirrorGap);
    }
    let key = |key: &str| serde_json::to_string(key).expect("字符串总能序列化");
    let size = fields
        .iter()
        .map(|(k, v)| k.len() + v.len() + 4)
        .sum::<usize>()
        + entries.iter().map(|entry| entry.len() + 1).sum::<usize>()
        + 64;
    let mut text = String::with_capacity(size);
    text.push('{');
    let mut sep = "";
    for (name, json) in top {
        let _ = write!(text, "{sep}{}:{json}", key(name));
        sep = ",";
    }
    for (outer, inner) in &objects {
        let _ = write!(text, "{sep}{}:{{", key(outer));
        sep = ",";
        let mut inner_sep = "";
        for (field, json) in inner {
            let _ = write!(text, "{inner_sep}{}:{json}", key(field));
            inner_sep = ",";
        }
        if *outer == "snapshot" {
            let _ = write!(text, "{inner_sep}\"entries_offset\":{first},\"entries\":[");
            for (index, entry) in entries.iter().enumerate() {
                if index > 0 {
                    text.push(',');
                }
                text.push_str(entry);
            }
            text.push(']');
        }
        text.push('}');
    }
    text.push('}');
    Ok(text)
}

/// 连接一端持有的整帧镜像：快照头各字段的 JSON，加上条目镜像。
#[derive(Clone, Debug, Default)]
pub struct FrameMirror {
    header: BTreeMap<String, String>,
    entries: EntryMirror,
}

impl FrameMirror {
    /// 整段帧：发出或收到时各调一次，镜像变成这一帧的样子。条目读不出来时镜像作废。
    pub fn full(&mut self, frame: &Value) {
        self.header = header_fields(frame);
        let snapshot = &frame["snapshot"];
        let offset = snapshot["entries_offset"].as_u64().unwrap_or(0) as usize;
        match Vec::<AcpEntry>::deserialize(&snapshot["entries"]) {
            Ok(entries) => self.entries.splice(offset, &entries),
            Err(_) => self.entries.synced = false,
        }
    }

    /// 对方手里条目窗口的起点：最近一次整段帧的 `entries_offset`，之后随增量帧丢掉的前缀后移。
    /// 镜像作废后仍是作废前的位置，对方要重发整段帧时也拿它当界。
    pub fn window_start(&self) -> usize {
        self.entries.offset
    }

    /// 发送方：`frame` 是这一帧完整的快照头（条目不必带），`entries` 是从绝对下标 `base`
    /// 起的当前条目。算出相对镜像的变化，并应用到镜像上。增量帧表达不了时见
    /// [`EntryMirror::encode`]。
    pub fn encode(
        &mut self,
        frame: &Value,
        base: usize,
        entries: &[AcpEntry],
        from: usize,
        end: usize,
        keep_from: usize,
    ) -> Result<FrameDelta, MirrorGap> {
        let entries = self.encode_entries(base, entries, from, end, keep_from)?;
        Ok(FrameDelta {
            fields: self.encode_header(frame),
            entries,
        })
    }

    /// 发送方第一步：条目的变化。条目要在持有归约状态时读，所以和快照头分开算。
    pub fn encode_entries(
        &mut self,
        base: usize,
        entries: &[AcpEntry],
        from: usize,
        end: usize,
        keep_from: usize,
    ) -> Result<EntriesDelta, MirrorGap> {
        self.entries.encode(base, entries, from, end, keep_from)
    }

    /// [`Self::encode_entries`] 的按连接投影版本，见 [`EntryMirror::encode_with`]。
    pub fn encode_entries_with<'e>(
        &mut self,
        base: usize,
        entries: &'e [AcpEntry],
        from: usize,
        end: usize,
        keep_from: usize,
        project: impl Fn(usize, &'e AcpEntry) -> Cow<'e, AcpEntry>,
    ) -> Result<EntriesDelta, MirrorGap> {
        self.entries
            .encode_with(base, entries, from, end, keep_from, project)
    }

    /// 发送方第二步：快照头里变了的字段。
    pub fn encode_header(&mut self, frame: &Value) -> BTreeMap<String, Option<FieldPatch>> {
        let header = header_fields(frame);
        let mut fields: BTreeMap<String, Option<FieldPatch>> = self
            .header
            .keys()
            .filter(|key| !header.contains_key(*key))
            .map(|key| (key.clone(), None))
            .collect();
        for (key, new) in &header {
            let keep = match self.header.get(key) {
                Some(old) if old == new => continue,
                Some(old) => common_prefix(old, new),
                None => 0,
            };
            fields.insert(
                key.clone(),
                Some(FieldPatch {
                    keep,
                    tail: new[keep..].to_string(),
                }),
            );
        }
        self.header = header;
        fields
    }

    /// 接收方发现还原出的帧连 JSON 都不是：镜像已经坏了，作废到下一份整段帧。不作废的话，
    /// 之后只改了别的条目的增量照样拼得出合法的帧，坏条目旁边混进新条目。
    pub fn invalidate(&mut self) {
        self.entries.synced = false;
    }

    /// 应用一帧增量，还原出完整快照帧的 JSON 文本，跟整段帧一样解析：`snapshot.entries`
    /// 是从第一个变化的条目到末尾，`snapshot.entries_offset` 是它的下标，正是视图按下标
    /// 合并要的那一段。对不上时镜像作废，直到下一份整段帧。
    pub fn apply(&mut self, delta: &FrameDelta) -> Result<String, MirrorGap> {
        let result = self.apply_inner(delta);
        if result.is_err() {
            self.entries.synced = false;
        }
        result
    }

    fn apply_inner(&mut self, delta: &FrameDelta) -> Result<String, MirrorGap> {
        // 失败时镜像整个作废，等整段帧重建，快照头改到一半也无妨，不用先复制一份。
        for (key, patch) in &delta.fields {
            match patch {
                None => {
                    self.header.remove(key);
                }
                Some(patch) => match self.header.get_mut(key) {
                    Some(old) if patch.keep <= old.len() && old.is_char_boundary(patch.keep) => {
                        old.truncate(patch.keep);
                        old.push_str(&patch.tail);
                    }
                    None if patch.keep == 0 => {
                        self.header.insert(key.clone(), patch.tail.clone());
                    }
                    _ => return Err(MirrorGap),
                },
            }
        }
        let mut frame = Err(MirrorGap);
        let header = &self.header;
        self.entries.apply(&delta.entries, |first, entries| {
            frame = frame_text(header, first, entries);
        })?;
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_chat::{ToolCallStatus, ToolKind, ToolOutputPart};

    fn assistant(text: &str) -> AcpEntry {
        AcpEntry::Assistant {
            text: text.to_string(),
            thought: false,
        }
    }

    fn texts(entries: &[AcpEntry]) -> Vec<String> {
        entries.iter().map(entry_json).collect()
    }

    /// 接收方应用一帧增量，返回 `(第一个变化的下标, 从它到末尾的条目)`。
    fn receive(
        receiver: &mut EntryMirror,
        delta: &EntriesDelta,
    ) -> Result<(usize, Vec<AcpEntry>), MirrorGap> {
        let mut tail = (0, Vec::new());
        receiver.apply(delta, |first, entries| {
            tail = (
                first,
                entries
                    .iter()
                    .map(|text| serde_json::from_str(text).unwrap())
                    .collect(),
            );
        })?;
        Ok(tail)
    }

    /// 发送方和接收方各一份镜像，接收方的结果拼回视图里的条目。
    struct Link {
        sender: EntryMirror,
        receiver: EntryMirror,
        view: Vec<AcpEntry>,
    }

    impl Link {
        fn attach(entries: &[AcpEntry]) -> Self {
            let mut link = Self {
                sender: EntryMirror::default(),
                receiver: EntryMirror::default(),
                view: entries.to_vec(),
            };
            link.sender.splice(0, entries);
            link.receiver.splice(0, entries);
            link
        }

        fn send(&mut self, entries: &[AcpEntry], from: usize, keep_from: usize) -> EntriesDelta {
            let delta = self
                .sender
                .encode(0, entries, from, entries.len(), keep_from)
                .unwrap();
            let wire: EntriesDelta =
                serde_json::from_str(&serde_json::to_string(&delta).unwrap()).unwrap();
            let (first, tail) = receive(&mut self.receiver, &wire).unwrap();
            self.view.truncate(first);
            self.view.extend(tail);
            delta
        }
    }

    #[test]
    fn a_growing_reply_sends_only_the_new_text() {
        let mut entries = vec![AcpEntry::User("你好".into()), assistant("第一句")];
        let mut link = Link::attach(&entries);
        entries[1] = assistant("第一句，第二句");
        let delta = link.send(&entries, 1, 0);
        assert_eq!(delta.patches.len(), 1);
        assert!(
            delta.patches[0].tail.starts_with("，第二句"),
            "只发新增的文字：{:?}",
            delta.patches[0].tail
        );
        assert_eq!(texts(&link.view), texts(&entries));
    }

    #[test]
    fn unchanged_entries_before_the_change_are_not_resent() {
        let tool = AcpEntry::tool_call(
            "t1",
            "读文件",
            ToolKind::Read,
            ToolCallStatus::Completed,
            vec![ToolOutputPart::Text("x".repeat(100_000))],
        );
        let mut entries = vec![AcpEntry::User("看看".into()), tool, assistant("好")];
        let mut link = Link::attach(&entries);
        entries[2] = assistant("好的");
        let delta = link.send(&entries, 0, 0);
        let bytes: usize = delta.patches.iter().map(|patch| patch.tail.len()).sum();
        assert!(bytes < 100, "工具输出不能跟着重发，实际 {bytes} 字节");
        assert_eq!(texts(&link.view), texts(&entries));
    }

    #[test]
    fn growth_inside_a_tool_call_is_also_a_short_tail() {
        let tool = |output: &str| {
            AcpEntry::tool_call(
                "t1",
                "跑命令",
                ToolKind::Execute,
                ToolCallStatus::InProgress,
                vec![ToolOutputPart::Terminal {
                    id: "term".into(),
                    output: output.into(),
                    truncated: false,
                    exit_code: None,
                    signal: None,
                }],
            )
        };
        let mut entries = vec![tool(&"line\n".repeat(10_000))];
        let mut link = Link::attach(&entries);
        entries[0] = tool(&format!("{}done\n", "line\n".repeat(10_000)));
        let delta = link.send(&entries, 0, 0);
        assert!(delta.patches[0].tail.len() < 200);
        assert_eq!(texts(&link.view), texts(&entries));
    }

    #[test]
    fn new_replaced_and_removed_entries_round_trip() {
        let mut entries = vec![assistant("a"), assistant("b"), assistant("c")];
        let mut link = Link::attach(&entries);
        entries[1] = AcpEntry::Divider("换了".into());
        entries.push(assistant("d"));
        link.send(&entries, 1, 0);
        assert_eq!(texts(&link.view), texts(&entries));
        entries.truncate(2);
        link.send(&entries, 2, 0);
        assert_eq!(texts(&link.view), texts(&entries));
    }

    #[test]
    fn multibyte_text_never_splits_a_character() {
        let mut entries = vec![assistant("你")];
        let mut link = Link::attach(&entries);
        // 「你」和「伱」的 UTF-8 前两个字节相同，按字节的公共前缀会落在字符中间。
        entries[0] = assistant("伱");
        link.send(&entries, 0, 0);
        assert_eq!(texts(&link.view), texts(&entries));
    }

    #[test]
    fn trimmed_entries_come_back_whole_when_they_change_again() {
        let mut entries = vec![assistant("旧回合"), assistant("新回合")];
        let mut link = Link::attach(&entries);
        // 旧回合已经收尾，双方丢掉它的镜像。
        entries[1] = assistant("新回合继续");
        link.send(&entries, 1, 1);
        // 收尾时又改了旧回合那条：镜像里没有，只能整条发。
        entries[0] = assistant("旧回合（已改）");
        let delta = link.send(&entries, 0, 1);
        assert_eq!(delta.patches[0].keep, 0);
        assert_eq!(texts(&link.view), texts(&entries));
    }

    #[test]
    fn a_receiver_without_the_base_waits_for_a_full_frame() {
        let mut entries = vec![assistant("a")];
        let mut sender = EntryMirror::default();
        sender.splice(0, &entries);
        entries[0] = assistant("ab");
        let delta = sender.encode(0, &entries, 0, 1, 0).unwrap();

        let mut receiver = EntryMirror::default();
        assert_eq!(
            receive(&mut receiver, &delta),
            Err(MirrorGap),
            "没收到过整段帧，增量要作废"
        );
        receiver.splice(0, &entries);
        entries[0] = assistant("abc");
        let delta = sender.encode(0, &entries, 0, 1, 0).unwrap();
        let (_, tail) = receive(&mut receiver, &delta).unwrap();
        assert_eq!(texts(&tail), texts(&entries));
    }

    #[test]
    fn a_trimmed_sender_that_cannot_fill_the_receivers_gap_asks_for_a_full_frame() {
        // 对方停在 [2, 3)。父镜像一次合并就收完上一轮、开了下一轮，把前缀裁到 4：
        // 下标 3 对方没收到，发送方也没有了。以前这里在发送方 panic。
        let mut sender = EntryMirror::default();
        sender.splice(2, &[AcpEntry::User("A".into())]);
        let entries = vec![AcpEntry::User("B".into()), assistant("b")];
        assert_eq!(sender.encode(4, &entries, 3, 6, 3), Err(MirrorGap));
        // 镜像作废之后照样不能拿它算增量，直到下一份整段帧。
        assert_eq!(sender.encode(4, &entries, 4, 6, 4), Err(MirrorGap));
        sender.splice(4, &entries);
        assert!(sender.encode(4, &entries, 4, 6, 4).is_ok());
    }

    #[test]
    fn total_bytes_grow_linearly_with_a_streamed_reply() {
        let mut entries = vec![assistant("")];
        let mut link = Link::attach(&entries);
        let mut sent = 0;
        let mut text = String::new();
        for i in 0..1000 {
            text.push_str(&format!("[{i:04}] 一段流式输出\n"));
            entries[0] = assistant(&text);
            sent += link
                .send(&entries, 0, 0)
                .patches
                .iter()
                .map(|patch| patch.tail.len())
                .sum::<usize>();
        }
        let reply = entry_json(&entries[0]).len();
        assert!(
            sent < reply * 2,
            "流式回复总共发 {sent} 字节，回复本身 {reply} 字节"
        );
        assert_eq!(texts(&link.view), texts(&entries));
    }

    fn frame(revision: u64, phase: &str, entries: &[AcpEntry]) -> Value {
        serde_json::json!({
            "live": {"phase": phase, "history_len": 0},
            "snapshot": {
                "entries_offset": 0,
                "entries_total": entries.len(),
                "snapshot_revision": revision,
                "phase": phase,
                "available_commands": (0..50).map(|i| format!("/command-{i}")).collect::<Vec<_>>(),
                "entries": entries,
            },
            "provider_pid": 42,
        })
    }

    /// 发送方按 `frame` 编码，接收方还原，返回（线路上的字节数，还原出的帧）。
    fn round_trip(
        sender: &mut FrameMirror,
        receiver: &mut FrameMirror,
        frame: &Value,
    ) -> (usize, Value) {
        let entries: Vec<AcpEntry> =
            serde_json::from_value(frame["snapshot"]["entries"].clone()).unwrap();
        let delta = sender
            .encode(frame, 0, &entries, 0, entries.len(), 0)
            .unwrap();
        let wire = serde_json::to_string(&serde_json::json!({ "delta": delta })).unwrap();
        let decoded: FrameDelta =
            serde_json::from_value(serde_json::from_str::<Value>(&wire).unwrap()["delta"].clone())
                .unwrap();
        let restored = receiver.apply(&decoded).unwrap();
        (wire.len(), serde_json::from_str(&restored).unwrap())
    }

    fn attached(frame: &Value) -> (FrameMirror, FrameMirror) {
        let mut sender = FrameMirror::default();
        let mut receiver = FrameMirror::default();
        sender.full(frame);
        receiver.full(frame);
        (sender, receiver)
    }

    #[test]
    fn unchanged_header_fields_are_not_resent() {
        let entries = vec![assistant("一段回复")];
        let first = frame(1, "thinking", &entries);
        let (mut sender, mut receiver) = attached(&first);
        let mut entries = entries;
        entries[0] = assistant("一段回复，接着说");
        let next = frame(2, "thinking", &entries);
        let (bytes, restored) = round_trip(&mut sender, &mut receiver, &next);
        assert!(bytes < 200, "只该发修订号和新增文字，实际 {bytes} 字节");
        assert_eq!(restored["snapshot"]["snapshot_revision"], 2);
        assert_eq!(
            restored["snapshot"]["available_commands"],
            next["snapshot"]["available_commands"]
        );
        assert_eq!(restored["live"], next["live"]);
        assert_eq!(restored["provider_pid"], 42);
        assert_eq!(restored["snapshot"]["entries"], next["snapshot"]["entries"]);
    }

    /// 还原出的文本就是那一帧完整的样子，接收方按类型解析一次就行；要转义的字符原样
    /// 回来。
    #[test]
    fn a_restored_frame_is_the_full_frame_text() {
        let first = frame(1, "thinking", &[assistant("a")]);
        let (mut sender, mut receiver) = attached(&first);
        let entries = vec![
            assistant("a\"引号\"\n换行 🦀"),
            AcpEntry::User("\\反斜杠".into()),
        ];
        let mut next = frame(2, "thinking", &entries);
        next["snapshot"]["status_line"] = "\"状态\"\t🦀".into();
        let (_, restored) = round_trip(&mut sender, &mut receiver, &next);
        assert_eq!(restored, next);
        let typed: Vec<AcpEntry> =
            serde_json::from_value(restored["snapshot"]["entries"].clone()).unwrap();
        assert_eq!(texts(&typed), texts(&entries));
    }

    #[test]
    fn an_invalidated_mirror_rejects_deltas_until_a_full_frame() {
        let first = frame(1, "thinking", &[assistant("a")]);
        let (mut sender, mut receiver) = attached(&first);
        receiver.invalidate();
        let entries = vec![assistant("ab")];
        let delta = sender
            .encode(&frame(2, "thinking", &entries), 0, &entries, 0, 1, 0)
            .unwrap();
        assert_eq!(receiver.apply(&delta), Err(MirrorGap));
        receiver.full(&frame(2, "thinking", &entries));
        let entries = vec![assistant("abc")];
        let delta = sender
            .encode(&frame(3, "thinking", &entries), 0, &entries, 0, 1, 0)
            .unwrap();
        assert!(receiver.apply(&delta).is_ok());
    }

    #[test]
    fn changed_and_removed_header_fields_round_trip() {
        let first = frame(1, "thinking", &[]);
        let (mut sender, mut receiver) = attached(&first);
        let mut next = frame(2, "idle", &[]);
        next.as_object_mut().unwrap().remove("provider_pid");
        next["snapshot"]["status_line"] = "完成".into();
        let (_, restored) = round_trip(&mut sender, &mut receiver, &next);
        assert_eq!(restored["live"]["phase"], "idle");
        assert_eq!(restored["snapshot"]["status_line"], "完成");
        assert!(restored.get("provider_pid").is_none());
    }

    #[test]
    fn a_receiver_without_a_full_frame_rejects_deltas() {
        let first = frame(1, "thinking", &[assistant("a")]);
        let mut sender = FrameMirror::default();
        sender.full(&first);
        let entries = vec![assistant("ab")];
        let delta = sender
            .encode(&frame(2, "thinking", &entries), 0, &entries, 0, 1, 0)
            .unwrap();
        let mut receiver = FrameMirror::default();
        assert_eq!(receiver.apply(&delta), Err(MirrorGap));
    }
}
