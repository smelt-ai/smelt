import type { JSX, StyleProp, ViewStyle } from "../nsh/types";
import type { FileLinkPress } from "./sdk";

export interface SmeltConversationStart {
  fork?: {
    provider_session_id: string;
    cut?: any;
  } | null;
  prefill?: string | null;
}

export interface SmeltConversationSpec {
  agent: string;
  cwd: string;
  binding?: any;
}

/** `<SmeltConversation>` 的命令式接口（`conversationRef` 给出）。 */
export interface SmeltConversationApi {
  /** 往输入框里追加文本（如 `smelt.sessions/send-text`）：接在草稿后面，光标放到末尾并聚焦输入框。 */
  insertText(text: string): void;
}

export interface SmeltConversationProps {
  machine: string | null;
  sessionId: string;
  directoryAcp?: any | null;
  spec?: SmeltConversationSpec | null;
  /** 新起会话的参数（fork / prefill）：只在建会话时用，会话起来以后再连不带它。 */
  start?: SmeltConversationStart | null;
  initialConfig?: Array<[string, string]>;
  placeholder?: string | null;
  /** 嵌入模式（如自动化运行页）：隐藏浮动标题胶囊。 */
  embedded?: boolean;
  /** 是否可见（非活动页时传 false，暂停所有旋转动画）。 */
  active?: boolean;
  title?: string | null;
  safeArea?: {
    title_bar?: boolean;
    top_left?: number;
    top_right?: number;
  } | null;
  focusSeq?: number;
  /** 挂上时给出命令式接口，卸下时给 `null`。 */
  conversationRef?: (api: SmeltConversationApi | null) => void;
  refreshModelsSeq?: number;
  readOnly?: boolean;
  style?: StyleProp<ViewStyle>;
  onAtLatestChange?: (atLatest: boolean) => void;
  onFocusIn?: () => void;
  onFork?: (req: { provider_session_id: string; cut: any; prompt: string }) => void;
  onNewSession?: () => void;
  onOpenConversation?: (sid: string) => void;
  onManageCapabilities?: (byAgent: boolean) => void;
  onOpenAgentMemory?: (agentId: string) => void;
  onConfigSelected?: (agentId: string, configId: string, valueId: string) => void;
  onRevealInList?: () => void;
}

/**
 * 对话的草稿、展开状态、读到哪按会话存在内存里，组件卸下再挂上都还在。会话没了（删掉、归档、
 * 机器移除）时由嵌入方调用，丢掉这些状态。
 */
export declare function forgetConversation(machine: string | null, sessionId: string): void;

export interface FilePreviewTarget {
  machine: string | null;
  path: string;
  line: number | null;
  /** 显示相对路径用的目录。 */
  cwd: string | null;
}

/**
 * 处理一次文件链接点按：按住 ⌘（其它系统 Ctrl）在文件视图里定位，本机的视频、PDF 这类交给系统
 * 快速查看，其余交给 `show`。
 */
export declare function pressFileLink(
  link: FileLinkPress,
  cwd: string | null,
  show: (target: FilePreviewTarget) => void,
): void;

/** 文件预览弹窗：`target` 有值就开着。 */
export declare function FilePreview(props: {
  target: () => FilePreviewTarget | null;
  onChange: (target: FilePreviewTarget | null) => void;
}): JSX.Element;

export declare function SmeltConversation(props: SmeltConversationProps): JSX.Element;
