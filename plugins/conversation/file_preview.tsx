// 对话里的文件链接：单击预览（本机的视频、PDF 这类直接交给系统快速查看，其余在弹窗里只读看），
// ⌘ 单击（其它系统 Ctrl）在文件视图里定位。弹窗挂在每段 Markdown 自己身上，同一时刻只开一个。
import { cleanup, computed, Scroll, signal, Text, View } from "nsh";
import {
  blobUrl,
  callDetail,
  DIALOG_SURFACE_CLASS,
  fetchFile,
  imageZoom,
  localOs,
  openFile,
  openPath,
  pathParent,
  pathStyle,
  quickLook,
  revealPath,
  SmeltButton,
  SmeltDialog,
  SmeltEditor,
  SmeltIcon,
  SmeltMarkdown,
  SmeltZoomBadge,
  SmeltZoomImage,
  theme,
} from "smelt/sdk";
import type { BlobAt, FileLinkPress } from "smelt/sdk";
import { ct } from "./i18n.ts";
import {
  fileLinkIntent,
  formatBytes,
  formatFetchProgress,
  isMarkdownFile,
  prefersQuickLook,
  previewLanguageForPath,
  relativePathToCwd,
} from "./model.js";

/** 大过这个的远程文件，下之前先问一句。 */
const CONFIRM_DOWNLOAD_BYTES = 500 * 1024 * 1024;
/** 远程拉大文件、大图比一般调用慢，和文件视图一样给两分钟。 */
const FILE_OPEN_TIMEOUT_MS = 120_000;
/** 正文和图片以 Blob 交来，不进插件的 JS 堆。 */
const FILE_OPEN_BLOBS: BlobAt[] = [
  "/content/text",
  "/content/head",
  { at: "/content/data", base64: true, mime_at: "/content/mime" },
];

export interface FilePreviewTarget {
  machine: string | null;
  path: string;
  line: number | null;
  /** 显示相对路径用的目录。 */
  cwd: string | null;
}

type PreviewContent =
  | { kind: "loading" }
  /** `partial`：文件太大、这只是开头，整个文件多少字节。 */
  | { kind: "text"; blob: Blob; partial: number | null }
  | { kind: "image"; blob: Blob }
  | { kind: "unreadable"; message: string };

function locate(target: FilePreviewTarget): Promise<void> {
  return openFile({ machine: target.machine, path: target.path, line: target.line });
}

/** 按 `fileLinkIntent` 处理一次文件链接点按；要弹窗时交给 `show`。 */
export function pressFileLink(
  link: FileLinkPress,
  cwd: string | null,
  show: (target: FilePreviewTarget) => void,
) {
  const target: FilePreviewTarget = { machine: link.machine, path: link.path, line: link.line, cwd };
  const intent = fileLinkIntent(link, localOs());
  if (intent === "reveal") {
    void locate(target).catch((error) => console.error("[conversation] openFile failed:", error));
  } else if (intent === "quick_look") {
    // 系统没认出来（文件不在了之类）就退回弹窗，在那里说明原因。
    void quickLook(link.path).catch(() => show(target));
  } else {
    show(target);
  }
}

/** `<SmeltMarkdown>` 加上文件链接的预览弹窗。 */
export function LinkedMarkdown(props: {
  markdown?: string;
  markdownUrl?: string;
  cwd?: string | null;
  machine?: string | null;
  streaming?: boolean;
  styles?: Record<string, any>;
}) {
  const target = signal<FilePreviewTarget | null>(null);
  return (
    <>
      <SmeltMarkdown
        markdown={props.markdown}
        markdownUrl={props.markdownUrl}
        cwd={props.cwd}
        machine={props.machine}
        streaming={props.streaming}
        imageThumbnails={true}
        styles={props.styles}
        onFileLinkPress={(link) => pressFileLink(link, props.cwd ?? null, target.set)}
      />
      <FilePreview target={target} onChange={target.set} />
    </>
  );
}

/** 文件预览弹窗：`target` 有值就开着，配合 `pressFileLink` 用。 */
export function FilePreview(props: {
  target: () => FilePreviewTarget | null;
  onChange: (target: FilePreviewTarget | null) => void;
}) {
  // 开过一次才挂弹窗：多数地方从不点链接，不必各挂一个；关上时留着上一次的，淡出途中不变样。
  const shown = computed(
    (prev: FilePreviewTarget | null | undefined) => props.target() ?? prev ?? null,
  );
  return (
    <If when={shown() != null}>
      <FilePreviewDialog
        target={props.target}
        onNavigate={(next) => props.onChange(next)}
        onClose={() => props.onChange(null)}
      />
    </If>
  );
}

export function FilePreviewDialog(props: {
  target: () => FilePreviewTarget | null;
  onNavigate: (target: FilePreviewTarget) => void;
  onClose: () => void;
}) {
  // 每换一个文件重建一份内容：读到哪一步、源码还是预览都从头算。
  return (
    <SmeltDialog
      open={props.target() != null}
      onOpenChange={({ open }: any) => {
        if (!open) props.onClose();
      }}
      class="m-auto"
    >
      <Each of={props.target() ? [props.target()!] : []} key={(t: FilePreviewTarget) => `${t.machine ?? ""}\0${t.path}\0${t.line ?? ""}`}>
        {(t: () => FilePreviewTarget) => (
          <FilePreviewBody target={t()} onNavigate={props.onNavigate} onClose={props.onClose} />
        )}
      </Each>
    </SmeltDialog>
  );
}

function FilePreviewBody(props: {
  target: FilePreviewTarget;
  onNavigate: (target: FilePreviewTarget) => void;
  onClose: () => void;
}) {
  const look = theme;
  const target = props.target;
  const isMac = localOs() === "darwin";
  const local = target.machine == null;
  const markdown = isMarkdownFile(target.path);
  const content = signal<PreviewContent>({ kind: "loading" });
  // Markdown 默认看渲染结果；链接带了行号就是要看那一行，给源码。
  const showSource = signal(!markdown || target.line != null);
  const actionError = signal<string | null>(null);
  /** 远程文件正往本机拉：已下 / 总字节。`confirm` 有值时是大文件在等用户点「下载」。 */
  const fetching = signal<{
    fetched: number;
    size: number;
    confirm: ((ok: boolean) => void) | null;
  } | null>(null);
  // 每次开始下载加一：取消后再点，上一轮还在路上的那段回来时认得出自己作废了。
  let fetchSeq = 0;
  cleanup(() => {
    fetchSeq += 1;
  });

  /**
   * 交给系统看：快速查看（macOS）或默认应用。远程的先拉进本机缓存，下载进度显示在正文里；
   * 打开了就关掉弹窗，系统的窗口接着显示。
   */
  const openWithSystem = (how: "quick_look" | "default") => {
    if (fetching()) return;
    actionError.set(null);
    const seq = ++fetchSeq;
    const live = () => seq === fetchSeq;
    if (!local) fetching.set({ fetched: 0, size: 0, confirm: null });
    fetchFile(target.machine, target.path, {
      onProgress: (p) => {
        if (live()) fetching.set(local ? null : { fetched: p.fetched, size: p.size, confirm: null });
      },
      cancelled: () => !live(),
      confirm: (p) =>
        p.size - p.fetched <= CONFIRM_DOWNLOAD_BYTES ||
        new Promise<boolean>((resolve) => {
          if (!live()) return resolve(false);
          fetching.set({ fetched: p.fetched, size: p.size, confirm: resolve });
        }),
    })
      .then(async (path) => {
        if (!live()) return;
        fetching.set(null);
        if (path == null) return;
        await (how === "quick_look" ? quickLook(path) : openPath(path));
        props.onClose();
      })
      .catch((error: any) => {
        if (!live()) return;
        fetching.set(null);
        actionError.set(error?.message ?? String(error));
      });
  };
  const cancelFetch = () => {
    fetching()?.confirm?.(false);
    fetchSeq += 1;
    fetching.set(null);
  };
  const systemAction = (): "quick_look" | "default" => (isMac ? "quick_look" : "default");

  // 远程的视频、PDF 这类应用内看不了，不读内容，直接拉下来交给系统。
  if (!local && prefersQuickLook(target.path)) {
    content.set({ kind: "unreadable", message: ct("file.system_only") });
    openWithSystem(systemAction());
  } else void callDetail(
    target.machine,
    "file.open",
    { path: target.path },
    FILE_OPEN_TIMEOUT_MS,
    FILE_OPEN_BLOBS,
  ).then((outcome) => {
    if (!outcome.ok) {
      content.set({ kind: "unreadable", message: ct("file.error", { error: outcome.message }) });
      return;
    }
    const c = outcome.value?.content;
    if (c?.kind === "text" && c.text instanceof Blob) {
      content.set({ kind: "text", blob: c.text, partial: null });
    } else if (c?.kind === "too_large" && c.head instanceof Blob) {
      // 太大的文本：只读地看开头，整个文件交给系统。
      content.set({ kind: "text", blob: c.head, partial: Number(c.size ?? 0) });
    } else if (c?.kind === "image" && c.data instanceof Blob && c.data.size > 0 && c.mime) {
      content.set({ kind: "image", blob: c.data });
    } else if (c?.kind === "image") {
      content.set({ kind: "unreadable", message: ct("file.bad_image") });
    } else if (c?.kind === "too_large") {
      content.set({
        kind: "unreadable",
        message: ct("file.too_large", {
          size: (Number(c.size ?? 0) / (1024 * 1024)).toFixed(1),
          limit: Math.floor(Number(c.limit ?? 0) / (1024 * 1024)),
        }),
      });
    } else {
      content.set({ kind: "unreadable", message: ct("file.binary") });
    }
  });

  const textBlob = computed(() => {
    const c = content();
    return c.kind === "text" ? c.blob : null;
  });
  const imageBlob = computed(() => {
    const c = content();
    return c.kind === "image" ? c.blob : null;
  });
  const partialSize = computed(() => {
    const c = content();
    return c.kind === "text" ? c.partial : null;
  });
  const textUrl = blobUrl(textBlob);
  const imageUrl = blobUrl(imageBlob);
  const zoom = imageZoom();
  const title = relativePathToCwd(target.path, target.cwd) + (target.line != null ? `:${target.line}` : "");

  const attempt = (action: () => Promise<void>, close = false) => {
    actionError.set(null);
    action()
      .then(() => {
        if (close) props.onClose();
      })
      .catch((error: any) => actionError.set(error?.message ?? String(error)));
  };

  return (
    <View
      class={`flex-col ${DIALOG_SURFACE_CLASS} overflow-hidden`}
      style={{ width: 920, maxWidth: "92%", height: 640, maxHeight: "84%" }}
    >
      {/* 顶栏：路径 + 操作 + 关闭 */}
      <View
        class="bg-card border-b border-b-border"
        style={{
          height: 44,
          paddingHorizontal: 14,
          flexDirection: "row",
          alignItems: "center",
          gap: 4,
          flexShrink: 0,
        }}
      >
        <SmeltIcon path="icons/file.svg" size={14} color={look().palette.muted} />
        <Text
          class="text-(length:--type-ui) font-[530] text-foreground"
          style={{ flex: 1, minWidth: 0, marginLeft: 4, numberOfLines: 1 }}
        >
          {title}
        </Text>
        <If when={Boolean(actionError())}>
          <Text class="text-(length:--type-text-xsmall) text-bad" style={{ flexShrink: 1, numberOfLines: 1 }}>
            {actionError() ?? ""}
          </Text>
        </If>
        <If when={markdown && textBlob() != null}>
          <SmeltButton
            variant="quiet"
            size="sm"
            label={showSource() ? ct("file.show_preview") : ct("file.show_source")}
            onPress={() => showSource.set(!showSource())}
          />
        </If>
        <SmeltZoomBadge zoom={zoom} />
        <If when={isMac}>
          <SmeltButton
            variant="quiet"
            size="sm"
            icon="icons/eye.svg"
            tooltip={local ? ct("file.quick_look") : ct("file.fetch_quick_look")}
            accessibilityLabel={ct("file.quick_look")}
            onPress={() => openWithSystem("quick_look")}
          />
        </If>
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/external-link.svg"
          tooltip={local ? ct("file.open_default") : ct("file.fetch_open_default")}
          accessibilityLabel={ct("file.open_default")}
          onPress={() => openWithSystem("default")}
        />
        <If when={local}>
          <SmeltButton
            variant="quiet"
            size="sm"
            icon="icons/folder-open.svg"
            tooltip={isMac ? ct("file.reveal_finder") : ct("file.reveal_manager")}
            accessibilityLabel={isMac ? ct("file.reveal_finder") : ct("file.reveal_manager")}
            onPress={() => attempt(() => revealPath(target.path))}
          />
        </If>
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/folder-tree.svg"
          label={ct("file.locate")}
          onPress={() => attempt(() => locate(target), true)}
        />
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/close.svg"
          accessibilityLabel={ct("action.close")}
          onPress={props.onClose}
        />
      </View>

      {/* 下载进度 / 大文件确认；只读到开头的大文本说明一句 */}
      <If when={fetching() != null}>
        <FetchStrip progress={() => fetching()} onCancel={cancelFetch} />
      </If>
      <If when={fetching() == null && partialSize() != null}>
        <View class="border-b border-b-border" style={stripStyle}>
          <Text class="text-(length:--type-text-xsmall) text-muted-foreground" style={{ flex: 1, numberOfLines: 1 }}>
            {ct("file.partial", {
              shown: formatBytes(textBlob()?.size ?? 0),
              total: formatBytes(partialSize() ?? 0),
            })}
          </Text>
        </View>
      </If>

      {/* 正文 */}
      <View style={{ flex: 1, minHeight: 0, minWidth: 0 }}>
        <If when={content().kind === "loading"}>
          <Centered>
            <Text class="text-(length:--type-ui) text-muted-foreground">{ct("file.loading")}</Text>
          </Centered>
        </If>
        <If when={content().kind === "unreadable"}>
          <Centered>
            <Text
              class="text-(length:--type-ui) leading-(--leading-ui) font-[530] text-muted-foreground"
              style={{ maxWidth: 420, textAlign: "center" }}
            >
              {(() => {
                const c = content();
                return c.kind === "unreadable" ? c.message : "";
              })()}
            </Text>
            <If when={fetching() == null}>
              <View style={{ flexDirection: "row", gap: 8 }}>
                <If when={isMac}>
                  <SmeltButton
                    size="sm"
                    icon="icons/eye.svg"
                    label={local ? ct("file.quick_look") : ct("file.fetch_quick_look")}
                    onPress={() => openWithSystem("quick_look")}
                  />
                </If>
                <SmeltButton
                  size="sm"
                  icon="icons/external-link.svg"
                  label={local ? ct("file.open_default") : ct("file.fetch_open_default")}
                  onPress={() => openWithSystem("default")}
                />
              </View>
            </If>
          </Centered>
        </If>
        <If when={imageBlob() != null}>
          <View style={{ flex: 1, minHeight: 0, padding: 16 }}>
            <SmeltZoomImage src={imageUrl() ?? ""} zoom={zoom} />
          </View>
        </If>
        <If when={textBlob() != null && showSource()}>
          <SmeltEditor
            editorRef={(api: any) => {
              if (!api || target.line == null) return;
              try {
                api.goToLine(Math.max(0, Math.floor(target.line) - 1));
              } catch {
                // 正文还没挂上时忽略。
              }
            }}
            valueUrl={textUrl()}
            language={previewLanguageForPath(target.path)}
            readOnly={true}
            lineNumbers={true}
            softWrap={false}
            accessibilityLabel={target.path}
          />
        </If>
        <If when={textBlob() != null && !showSource()}>
          <Scroll style={{ flex: 1, width: "100%", height: "100%" }}>
            <View style={{ padding: 14, width: "100%", minWidth: 0 }}>
              <SmeltMarkdown
                markdownUrl={textUrl()}
                cwd={pathParent(pathStyle(target.machine), target.path)}
                machine={target.machine}
                onFileLinkPress={(link) =>
                  pressFileLink(link, target.cwd, (next) => props.onNavigate(next))
                }
              />
            </View>
          </Scroll>
        </If>
      </View>
    </View>
  );
}

const stripStyle = {
  flexDirection: "row",
  alignItems: "center",
  gap: 10,
  paddingHorizontal: 14,
  height: 36,
  flexShrink: 0,
} as const;

/** 下载进度条 +「已下 / 总共」+ 取消；大文件还没开始时问要不要下。 */
function FetchStrip(props: {
  progress: () => { fetched: number; size: number; confirm: ((ok: boolean) => void) | null } | null;
  onCancel: () => void;
}) {
  const ratio = () => {
    const p = props.progress();
    return p && p.size > 0 ? Math.min(1, p.fetched / p.size) : 0;
  };
  const asking = () => props.progress()?.confirm != null;
  return (
    <View class="border-b border-b-border" style={stripStyle}>
      <Text
        class="text-(length:--type-text-xsmall) text-muted-foreground tabular-nums"
        style={{ flexShrink: 1, numberOfLines: 1 }}
      >
        {asking()
          ? ct("file.fetch_confirm", {
              size: formatBytes((props.progress()?.size ?? 0) - (props.progress()?.fetched ?? 0)),
            })
          : formatFetchProgress(props.progress(), ct)}
      </Text>
      <If
        when={asking()}
        else={
          <View class="bg-muted rounded-full overflow-hidden" style={{ flex: 1, height: 4 }}>
            <View class="bg-primary rounded-full" style={{ width: `${Math.round(ratio() * 100)}%`, height: 4 }} />
          </View>
        }
      >
        <View style={{ flex: 1 }} />
        <SmeltButton size="sm" label={ct("file.fetch_download")} onPress={() => props.progress()?.confirm?.(true)} />
      </If>
      <SmeltButton size="sm" variant="quiet" label={ct("file.fetch_cancel")} onPress={props.onCancel} />
    </View>
  );
}

function Centered(props: { children?: any }) {
  return (
    <View
      style={{
        flex: 1,
        minWidth: 0,
        minHeight: 0,
        alignItems: "center",
        justifyContent: "center",
        gap: 12,
        paddingHorizontal: 16,
      }}
    >
      {props.children}
    </View>
  );
}
