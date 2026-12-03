// 智能体群组插件（`smelt.groups`）的状态、事件和命令。
// 群和成员来自 `group.changed` 快照；当前群的消息先拉一页，之后按 `group.message_changed` 逐条覆盖。

import { signal } from "nsh";
import {
  bootTask,
  call,
  currentTheme,
  daemonStateStatus,
  initHost,
  onCommand,
  onEvent,
  pathStyle,
  projectLabels,
  registerCommands,
  registerContextMenuItems,
  registerTopics,
  registerViews,
  run,
  sessionStates,
  t,
  text,
  workspaceDirectory,
} from "smelt/sdk";
import {
  CMD_ADD_CONVERSATION,
  CMD_CREATE_FOR_PROJECT,
  CMD_OPEN_GROUP,
  FULL_CMD_ADD_CONVERSATION,
  FULL_CMD_CREATE_FOR_PROJECT,
  MAIN_VIEW,
  MAIN_VIEW_NAME,
  OPEN_VIEW_CMD,
  PROJECT_MENU,
  SESSION_MENU,
  TOPIC_GROUP_MESSAGE_CHANGED,
  TOPIC_GROUPS_CHANGED,
} from "../contract.js";
import {
  applyMentionSuggestion,
  linkableConversations,
  normalizeAlias,
  sortGroups,
  suggestAliasFromTitle,
  upsertMessages,
} from "../model.js";

export { currentTheme };

export interface GroupMember {
  id: string;
  alias: string;
  session_id: string;
  owned: boolean;
  coordinator: boolean;
  role: string;
  created_at_ms: number;
}

export interface Group {
  id: string;
  title: string;
  description: string;
  project_root?: string | null;
  paused: boolean;
  created_at_ms: number;
  updated_at_ms: number;
  members: GroupMember[];
  last_seq: number;
  last_message_at_ms?: number | null;
}

export type MentionStatus = "queued" | "delivered" | "skipped" | "failed";

export interface GroupMention {
  member_id: string;
  alias: string;
  status: MentionStatus;
  reason?: string | null;
}

export interface GroupMessage {
  id: string;
  group_id: string;
  seq: number;
  sender_member_id?: string | null;
  sender_alias?: string | null;
  content: string;
  created_at_ms: number;
  mentions: GroupMention[];
}

export interface AgentOption {
  id: string;
  label: string;
}

export const groups = signal<Group[]>([]);
export const selectedGroupId = signal<string | null>(null);
export const messages = signal<GroupMessage[]>([]);
export const hasMoreMessages = signal<boolean>(false);
export const loadingMessages = signal<boolean>(false);
export const pageError = signal<string | null>(null);

export const composerText = signal<string>("");
export const sending = signal<boolean>(false);

/** 右侧看哪个成员的对话；`null` 是收起。 */
export const inspectedMemberId = signal<string | null>(null);

export const createDialogOpen = signal<boolean>(false);
export const createTitle = signal<string>("");
export const createDescription = signal<string>("");
export const createProjectRoot = signal<string | null>(null);
export const createError = signal<string | null>(null);
export const createBusy = signal<boolean>(false);

export const editDialogOpen = signal<boolean>(false);
export const editTitle = signal<string>("");
export const editDescription = signal<string>("");
export const editError = signal<string | null>(null);
export const editBusy = signal<boolean>(false);

export const addMemberDialogOpen = signal<boolean>(false);
export const addMemberSource = signal<"new" | "existing">("new");
export const addMemberAlias = signal<string>("");
export const addMemberAgent = signal<string>("");
export const addMemberSessionId = signal<string>("");
export const addMemberRole = signal<string>("");
export const addMemberCoordinator = signal<boolean>(false);
export const addMemberError = signal<string | null>(null);
export const addMemberBusy = signal<boolean>(false);
export const availableAgents = signal<AgentOption[]>([]);

export const deleteDialogOpen = signal<boolean>(false);
export const deleteBusy = signal<boolean>(false);

const MESSAGE_PAGE_SIZE = 50;
let booted = false;
let loadSeq = 0;

function errText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (error && typeof error === "object" && "message" in error) {
    return String((error as any).message ?? "");
  }
  return String(error ?? "");
}

function reportActionError(error: unknown) {
  pageError.set(t("error.action_failed", { error: errText(error) }));
}

export function clearError() {
  pageError.set(null);
}

export function activeGroup(): Group | null {
  const id = selectedGroupId();
  return groups().find((group) => group.id === id) ?? null;
}

function memberState(member: GroupMember): any {
  return sessionStates(null).find((item: any) => item?.id === member.session_id) ?? null;
}

/** 成员会话现在的状态：`needs_you` / `running` / `idle`，没打开是 `null`。 */
export function memberStatus(member: GroupMember): "needs_you" | "running" | "idle" | null {
  const state = memberState(member);
  return state ? daemonStateStatus(state) : null;
}

/** 成员会话是不是免审批：`true` 全权限，`false` 执行工具逐次问你，不知道（没打开）是 `null`。 */
export function memberFullAccess(member: GroupMember): boolean | null {
  const value = memberState(member)?.full_access;
  return typeof value === "boolean" ? value : null;
}

export function linkableSessions() {
  const used = new Set((activeGroup()?.members ?? []).map((member) => member.session_id));
  return linkableConversations(workspaceDirectory(null), used);
}

async function fetchAgentOptions() {
  try {
    const catalog = await call(null, "new_session.catalog", {});
    const list: AgentOption[] = Array.isArray(catalog?.agents)
      ? catalog.agents.map((agent: any) => ({
          id: String(agent.id),
          label: String(agent.label || agent.id),
        }))
      : [];
    availableAgents.set(list);
    if (list.length > 0 && !list.some((agent) => agent.id === addMemberAgent())) {
      addMemberAgent.set(list[0].id);
    }
  } catch (error) {
    addMemberError.set(t("error.action_failed", { error: errText(error) }));
  }
}

function applyGroups(list: Group[]) {
  const sorted = sortGroups(list);
  groups.set(sorted);
  const current = selectedGroupId();
  if (current && sorted.some((group) => group.id === current)) {
    const member = inspectedMemberId();
    if (member && !activeGroup()?.members.some((m) => m.id === member)) {
      inspectedMemberId.set(null);
    }
    return;
  }
  if (sorted[0]) void selectGroup(sorted[0].id);
  else {
    selectedGroupId.set(null);
    messages.set([]);
    inspectedMemberId.set(null);
  }
}

async function refreshGroups() {
  try {
    const result = await call(null, "group.list", {});
    applyGroups(Array.isArray(result?.groups) ? result.groups : []);
  } catch (error) {
    pageError.set(t("error.load_failed", { error: errText(error) }));
  }
}

export async function selectGroup(groupId: string) {
  if (selectedGroupId() !== groupId) {
    inspectedMemberId.set(null);
    composerText.set("");
  }
  selectedGroupId.set(groupId);
  pageError.set(null);
  const request = ++loadSeq;
  loadingMessages.set(true);
  try {
    const page = await call(null, "group.messages", {
      group_id: groupId,
      limit: MESSAGE_PAGE_SIZE,
    });
    if (request !== loadSeq) return;
    messages.set(Array.isArray(page?.messages) ? page.messages : []);
    hasMoreMessages.set(Boolean(page?.has_more));
  } catch (error) {
    if (request === loadSeq) reportActionError(error);
  } finally {
    if (request === loadSeq) loadingMessages.set(false);
  }
}

export async function loadEarlierMessages() {
  const groupId = selectedGroupId();
  const list = messages();
  if (!groupId || list.length === 0 || loadingMessages() || !hasMoreMessages()) return;
  loadingMessages.set(true);
  try {
    const page = await call(null, "group.messages", {
      group_id: groupId,
      before_seq: list[0].seq,
      limit: MESSAGE_PAGE_SIZE,
    });
    if (selectedGroupId() !== groupId) return;
    messages.set(upsertMessages(messages(), page?.messages ?? []));
    hasMoreMessages.set(Boolean(page?.has_more));
  } catch (error) {
    reportActionError(error);
  } finally {
    loadingMessages.set(false);
  }
}

/** 本机打开的项目，新建群时选群建对话开在哪。 */
export function openProjects(): { root: string; label: string }[] {
  const roots: string[] = Array.isArray(workspaceDirectory(null)?.projects)
    ? workspaceDirectory(null).projects
    : [];
  const labels = projectLabels(pathStyle(null), roots);
  return roots.map((root, index) => ({ root, label: labels[index] ?? root }));
}

export function openCreateDialog(projectRoot: string | null = null) {
  createTitle.set("");
  createDescription.set("");
  createProjectRoot.set(projectRoot ?? openProjects()[0]?.root ?? null);
  createError.set(null);
  createDialogOpen.set(true);
}

export async function submitCreateGroup() {
  const title = createTitle().trim();
  if (!title) {
    createError.set(t("error.title_required"));
    return;
  }
  createBusy.set(true);
  createError.set(null);
  try {
    const created: Group = await call(null, "group.create", {
      title,
      description: createDescription().trim(),
      project_root: createProjectRoot(),
    });
    createDialogOpen.set(false);
    groups.set(sortGroups([...groups().filter((g) => g.id !== created.id), created]));
    await selectGroup(created.id);
  } catch (error) {
    createError.set(t("error.action_failed", { error: errText(error) }));
  } finally {
    createBusy.set(false);
  }
}

export function openEditDialog() {
  const group = activeGroup();
  if (!group) return;
  editTitle.set(group.title);
  editDescription.set(group.description);
  editError.set(null);
  editDialogOpen.set(true);
}

export async function submitEditGroup() {
  const group = activeGroup();
  const title = editTitle().trim();
  if (!group) return;
  if (!title) {
    editError.set(t("error.title_required"));
    return;
  }
  editBusy.set(true);
  editError.set(null);
  try {
    await call(null, "group.update", {
      group_id: group.id,
      title,
      description: editDescription().trim(),
    });
    editDialogOpen.set(false);
  } catch (error) {
    editError.set(t("error.action_failed", { error: errText(error) }));
  } finally {
    editBusy.set(false);
  }
}

export function openAddMemberDialog(prefill?: { session_id: string; title?: string } | null) {
  addMemberError.set(null);
  addMemberRole.set("");
  addMemberCoordinator.set((activeGroup()?.members ?? []).length === 0);
  if (prefill?.session_id) {
    addMemberSource.set("existing");
    addMemberSessionId.set(prefill.session_id);
    addMemberAlias.set(suggestAliasFromTitle(prefill.title ?? ""));
  } else {
    addMemberSource.set("new");
    addMemberSessionId.set(linkableSessions()[0]?.session_id ?? "");
    addMemberAlias.set("");
  }
  addMemberDialogOpen.set(true);
  void fetchAgentOptions();
}

export async function submitAddMember() {
  const group = activeGroup();
  if (!group) return;
  const alias = normalizeAlias(addMemberAlias());
  if (!alias.ok) {
    addMemberError.set(
      alias.code === "reserved"
        ? t("error.alias_reserved", { alias: alias.value ?? "" })
        : t(alias.code === "length" ? "error.alias_length" : "error.alias_format"),
    );
    return;
  }
  const existing = addMemberSource() === "existing";
  if (existing && !addMemberSessionId()) {
    addMemberError.set(t("error.session_required"));
    return;
  }
  if (!existing && !addMemberAgent()) {
    addMemberError.set(t("error.agent_required"));
    return;
  }
  addMemberBusy.set(true);
  addMemberError.set(null);
  try {
    const member: GroupMember = await call(null, "group.member.add", {
      group_id: group.id,
      alias: alias.value,
      role: addMemberRole().trim(),
      coordinator: addMemberCoordinator(),
      source: existing
        ? { kind: "existing", session_id: addMemberSessionId() }
        : { kind: "new", agent_option_id: addMemberAgent() },
    });
    addMemberDialogOpen.set(false);
    inspectedMemberId.set(member.id);
  } catch (error) {
    addMemberError.set(t("error.action_failed", { error: errText(error) }));
  } finally {
    addMemberBusy.set(false);
  }
}

export async function sendGroupMessage() {
  const group = activeGroup();
  const content = composerText().trim();
  if (!group || !content || sending()) return;
  sending.set(true);
  pageError.set(null);
  try {
    const posted: GroupMessage = await call(null, "group.post", {
      group_id: group.id,
      content,
    });
    composerText.set("");
    if (selectedGroupId() === group.id) messages.set(upsertMessages(messages(), [posted]));
  } catch (error) {
    reportActionError(error);
  } finally {
    sending.set(false);
  }
}

export function insertMention(alias: string) {
  composerText.set(applyMentionSuggestion(composerText(), alias));
}

export async function togglePauseGroup() {
  const group = activeGroup();
  if (!group) return;
  try {
    await call(null, "group.update", { group_id: group.id, paused: !group.paused });
  } catch (error) {
    reportActionError(error);
  }
}

export async function confirmDeleteActiveGroup() {
  const group = activeGroup();
  if (!group || deleteBusy()) return;
  deleteBusy.set(true);
  try {
    await call(null, "group.delete", { group_id: group.id });
    deleteDialogOpen.set(false);
  } catch (error) {
    reportActionError(error);
  } finally {
    deleteBusy.set(false);
  }
}

/** 智能体互相唤醒到了上限：替用户发一句「继续」并 @ 回没叫醒的成员，次数重新数。 */
export async function continueAfterHopLimit(aliases: string[]) {
  const group = activeGroup();
  if (!group || aliases.length === 0 || sending()) return;
  sending.set(true);
  pageError.set(null);
  try {
    const content = `${aliases.map((alias) => `@${alias}`).join(" ")} ${t("hop_limit.message")}`;
    const posted: GroupMessage = await call(null, "group.post", { group_id: group.id, content });
    if (selectedGroupId() === group.id) messages.set(upsertMessages(messages(), [posted]));
  } catch (error) {
    reportActionError(error);
  } finally {
    sending.set(false);
  }
}

export async function setCoordinator(member: GroupMember, coordinator: boolean) {
  const group = activeGroup();
  if (!group) return;
  try {
    await call(null, "group.member.update", {
      group_id: group.id,
      member_id: member.id,
      coordinator,
    });
  } catch (error) {
    reportActionError(error);
  }
}

export async function removeMember(member: GroupMember) {
  const group = activeGroup();
  if (!group) return;
  try {
    await call(null, "group.member.remove", { group_id: group.id, member_id: member.id });
  } catch (error) {
    reportActionError(error);
  }
}

function onMessageChanged(message: any) {
  if (!message || typeof message !== "object") return;
  if (message.group_id !== selectedGroupId()) return;
  messages.set(upsertMessages(messages(), [message]));
}

export function bootGroups() {
  if (booted) return;
  booted = true;

  onEvent(
    (event: any) => {
      if (!event || typeof event !== "object" || event.machine != null) return;
      if (event.type === "runtime_topic") {
        const payload = event.message?.payload;
        if (event.topic === TOPIC_GROUPS_CHANGED && Array.isArray(payload?.groups)) {
          applyGroups(payload.groups);
        } else if (event.topic === TOPIC_GROUP_MESSAGE_CHANGED) {
          onMessageChanged(payload);
        }
      } else if (event.type === "reconnected") {
        // 断开期间的消息推不过来：重拉当前群这一页。
        const current = selectedGroupId();
        void refreshGroups().then(() => {
          if (current && selectedGroupId() === current) void selectGroup(current);
        });
      }
    },
    ["runtime_topic", "reconnected"],
  );

  onCommand(async ({ name, args }: { name: string; args?: any }) => {
    if (name === CMD_CREATE_FOR_PROJECT) {
      await run(OPEN_VIEW_CMD, { view: MAIN_VIEW });
      openCreateDialog(typeof args?.path === "string" ? args.path : null);
      return null;
    }
    if (name === CMD_ADD_CONVERSATION) {
      await run(OPEN_VIEW_CMD, { view: MAIN_VIEW });
      if (!activeGroup()) {
        pageError.set(t("error.no_groups_to_add"));
        openCreateDialog(null);
        return null;
      }
      const sessionId = typeof args?.session_id === "string" ? args.session_id : "";
      const title = linkableSessions().find((s) => s.session_id === sessionId)?.title;
      openAddMemberDialog(sessionId ? { session_id: sessionId, title } : null);
      return null;
    }
    if (name === CMD_OPEN_GROUP) {
      await run(OPEN_VIEW_CMD, { view: MAIN_VIEW });
      if (typeof args?.group_id === "string") await selectGroup(args.group_id);
      return null;
    }
    throw new Error(`Unknown command: ${name}`);
  });

  bootTask(async () => {
    await initHost(["sessions_data", "locale", "commands"]);
    await Promise.all([
      registerViews([
        {
          name: MAIN_VIEW_NAME,
          export: MAIN_VIEW_NAME,
          title: text("view.title"),
          icon: "icons/messages-square.svg",
        },
      ]),
      registerCommands([
        {
          name: CMD_CREATE_FOR_PROJECT,
          title: text("menu.create_for_project"),
          requires_args: true,
          args: ["path"],
        },
        {
          name: CMD_ADD_CONVERSATION,
          title: text("menu.add_conversation"),
          requires_args: true,
          args: ["session_id"],
        },
        {
          name: CMD_OPEN_GROUP,
          title: text("view.title"),
          requires_args: true,
          args: ["group_id"],
        },
      ]),
      // 群组只在本机（`machine: null`）：别的机器上的项目、对话菜单里不列。
      registerContextMenuItems(PROJECT_MENU, [
        {
          label: text("menu.create_for_project"),
          icon: "icons/messages-square.svg",
          image: null,
          machine: null,
          command: FULL_CMD_CREATE_FOR_PROJECT,
        },
      ]),
      registerContextMenuItems(SESSION_MENU, [
        {
          label: text("menu.add_conversation"),
          icon: "icons/messages-square.svg",
          image: null,
          machine: null,
          command: FULL_CMD_ADD_CONVERSATION,
        },
      ]),
      registerTopics([TOPIC_GROUPS_CHANGED, TOPIC_GROUP_MESSAGE_CHANGED]),
    ]);
  });
}
