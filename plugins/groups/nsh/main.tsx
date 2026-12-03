// 智能体群组插件（`smelt.groups`）的主视图：
// 左边群列表 | 中间群消息、待批准的唤醒和输入框 | 右边点开的成员的对话（`<SmeltConversation>`）。

import { computed, Scroll, Text, View } from "nsh";
import { Button as BaseButton, Input } from "nsh/base";
import { SmeltConversation } from "smelt/conversation";
import {
  DIALOG_SURFACE_CLASS,
  SmeltButton,
  SmeltDialog,
  SmeltIcon,
  SmeltMarkdown,
  SmeltSwitch,
  t,
  viewShown,
} from "smelt/sdk";
import { MAIN_VIEW } from "../contract.js";
import { activeMentionPrefix, formatShortTime, pendingApprovals } from "../model.js";
import {
  activeGroup,
  addMemberAgent,
  addMemberAlias,
  addMemberBusy,
  addMemberCoordinator,
  addMemberDialogOpen,
  addMemberError,
  addMemberRole,
  addMemberSessionId,
  addMemberSource,
  availableAgents,
  bootGroups,
  clearError,
  composerText,
  confirmDeleteActiveGroup,
  createBusy,
  createDescription,
  createDialogOpen,
  createError,
  createProjectRoot,
  createTitle,
  currentTheme,
  decideMention,
  deleteBusy,
  deleteDialogOpen,
  editBusy,
  editDescription,
  editDialogOpen,
  editError,
  editTitle,
  type Group,
  type GroupMember,
  type GroupMention,
  type GroupMessage,
  groups,
  hasMoreMessages,
  insertMention,
  inspectedMemberId,
  linkableSessions,
  loadEarlierMessages,
  loadingMessages,
  memberStatus,
  messages,
  openAddMemberDialog,
  openCreateDialog,
  openEditDialog,
  openProjects,
  pageError,
  removeMember,
  selectGroup,
  selectedGroupId,
  sendGroupMessage,
  sending,
  setCoordinator,
  submitAddMember,
  submitCreateGroup,
  submitEditGroup,
  togglePauseGroup,
} from "./state.ts";

bootGroups();

function TextInputField(props: {
  value: string;
  placeholder?: string;
  multiline?: boolean;
  onChange: (value: string) => void;
  onSubmit?: () => void;
}) {
  const look = currentTheme;
  return (
    <Input
      value={props.value}
      placeholder={props.placeholder}
      multiline={props.multiline}
      onChange={({ value }: { value: string }) => props.onChange(value)}
      onSubmit={props.onSubmit}
      class="rounded-(--radius) border border-input bg-card px-2 text-foreground"
      style={{
        ...(props.multiline ? { minHeight: 72 } : { height: 28 }),
        fontSize: look().type.ui.size,
        lineHeight: look().type.ui.line_height,
      }}
    />
  );
}

function FieldLabel(props: { text: string }) {
  const look = currentTheme;
  return (
    <Text
      style={{
        fontSize: look().type.text_xsmall.size,
        lineHeight: look().type.text_xsmall.line_height,
        color: look().palette.muted,
      }}
    >
      {props.text}
    </Text>
  );
}

function DialogTitle(props: { text: string }) {
  const look = currentTheme;
  return (
    <Text
      style={{
        fontSize: look().type.ui_medium.size,
        lineHeight: look().type.ui_medium.line_height,
        fontWeight: look().type.ui_medium.weight,
        color: look().palette.text,
      }}
    >
      {props.text}
    </Text>
  );
}

function ErrorLine(props: { text: string | null }) {
  const look = currentTheme;
  return (
    <If when={props.text != null}>
      <Text
        style={{
          fontSize: look().type.text_xsmall.size,
          lineHeight: look().type.text_xsmall.line_height,
          color: look().palette.bad,
        }}
      >
        {props.text ?? ""}
      </Text>
    </If>
  );
}

function DialogActions(props: {
  confirm: string;
  busy: boolean;
  danger?: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return (
    <View style={{ display: "flex", flexDirection: "row", justifyContent: "flex-end", gap: 8 }}>
      <SmeltButton variant="quiet" size="sm" label={t("dialog.cancel")} onPress={props.onCancel} />
      <SmeltButton
        variant={props.danger ? "danger" : "primary"}
        size="sm"
        disabled={props.busy}
        label={props.confirm}
        onPress={props.onConfirm}
      />
    </View>
  );
}

/** 成员会话现在的状态点颜色。 */
function statusColor(member: GroupMember): string {
  const palette = currentTheme().palette;
  switch (memberStatus(member)) {
    case "needs_you":
      return palette.need;
    case "running":
      return palette.accent;
    case "idle":
      return palette.ok;
    default:
      return palette.faint;
  }
}

function GroupListColumn() {
  const look = currentTheme;
  return (
    <View
      style={{
        width: 240,
        flexShrink: 0,
        height: "100%",
        borderRightWidth: 1,
        borderRightColor: look().palette.hair,
        display: "flex",
        flexDirection: "column",
      }}
    >
      <View
        style={{
          minHeight: 48,
          paddingLeft: 14,
          paddingRight: 10,
          borderBottomWidth: 1,
          borderBottomColor: look().palette.hair,
          display: "flex",
          flexDirection: "row",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
          flexShrink: 0,
        }}
      >
        <Text
          style={{
            fontSize: look().type.ui_medium.size,
            lineHeight: look().type.ui_medium.line_height,
            fontWeight: look().type.ui_medium.weight,
            color: look().palette.text,
          }}
        >
          {t("list.title")}
        </Text>
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/plus.svg"
          accessibilityLabel={t("list.new")}
          onPress={() => openCreateDialog(null)}
        />
      </View>

      <Scroll style={{ flex: 1, minHeight: 0, width: "100%" }}>
        <View style={{ padding: 8, display: "flex", flexDirection: "column", gap: 2 }}>
          <Each of={groups()} key={(g: Group) => g.id}>
            {(g: () => Group) => {
              const selected = computed(() => selectedGroupId() === g().id);
              return (
                <BaseButton
                  selected={selected()}
                  onPress={() => void selectGroup(g().id)}
                  style={{
                    width: "100%",
                    paddingLeft: 10,
                    paddingRight: 10,
                    paddingTop: 8,
                    paddingBottom: 8,
                    borderRadius: look().radius.row,
                    backgroundColor: selected() ? look().palette.row_selected : "transparent",
                    cursor: "default",
                    display: "flex",
                    flexDirection: "column",
                    alignItems: "stretch",
                    gap: 3,
                  }}
                  hoverStyle={{
                    backgroundColor: selected()
                      ? look().palette.row_selected
                      : look().palette.row_hover,
                  }}
                  activeStyle={{ backgroundColor: look().palette.row_selected }}
                >
                  <View
                    style={{
                      display: "flex",
                      flexDirection: "row",
                      alignItems: "center",
                      gap: 6,
                    }}
                  >
                    <Text
                      style={{
                        flex: 1,
                        minWidth: 0,
                        fontSize: look().type.ui.size,
                        lineHeight: look().type.ui.line_height,
                        fontWeight: selected() ? look().type.ui_medium.weight : look().type.ui.weight,
                        color: look().palette.text,
                        numberOfLines: 1,
                      }}
                    >
                      {g().title}
                    </Text>
                    <If when={g().pending_approval_count > 0}>
                      <View
                        style={{
                          width: 7,
                          height: 7,
                          borderRadius: 4,
                          backgroundColor: look().palette.need,
                          flexShrink: 0,
                        }}
                      />
                    </If>
                  </View>
                  <Text
                    style={{
                      fontSize: look().type.text_xsmall.size,
                      lineHeight: look().type.text_xsmall.line_height,
                      color: selected() ? look().palette.muted_selected : look().palette.faint,
                      numberOfLines: 1,
                    }}
                  >
                    {g().paused
                      ? `${t("list.paused")} · ${t("list.members_count", { count: g().members.length })}`
                      : t("list.members_count", { count: g().members.length })}
                  </Text>
                </BaseButton>
              );
            }}
          </Each>
        </View>
      </Scroll>
    </View>
  );
}

function GroupHeader() {
  const look = currentTheme;
  const group = computed(() => activeGroup());
  return (
    <View
      style={{
        minHeight: 48,
        paddingLeft: 16,
        paddingRight: 12,
        paddingTop: 8,
        paddingBottom: 8,
        borderBottomWidth: 1,
        borderBottomColor: look().palette.hair,
        display: "flex",
        flexDirection: "row",
        alignItems: "center",
        gap: 10,
        flexShrink: 0,
      }}
    >
      <View style={{ flex: 1, minWidth: 0, display: "flex", flexDirection: "column", gap: 2 }}>
        <Text
          style={{
            fontSize: look().type.ui_medium.size,
            lineHeight: look().type.ui_medium.line_height,
            fontWeight: look().type.ui_medium.weight,
            color: look().palette.text,
            numberOfLines: 1,
          }}
        >
          {group()?.paused ? `${group()?.title ?? ""} · ${t("list.paused")}` : (group()?.title ?? "")}
        </Text>
        <If when={Boolean(group()?.description)}>
          <Text
            style={{
              fontSize: look().type.text_xsmall.size,
              lineHeight: look().type.text_xsmall.line_height,
              color: look().palette.faint,
              numberOfLines: 1,
            }}
          >
            {group()?.description ?? ""}
          </Text>
        </If>
      </View>
      <View style={{ display: "flex", flexDirection: "row", alignItems: "center", gap: 4 }}>
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/plus.svg"
          label={t("header.add_member")}
          onPress={() => openAddMemberDialog(null)}
        />
        <SmeltButton
          variant="quiet"
          size="sm"
          icon={group()?.paused ? "icons/play.svg" : "icons/pause.svg"}
          label={group()?.paused ? t("header.resume") : t("header.pause")}
          onPress={() => void togglePauseGroup()}
        />
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/pencil.svg"
          accessibilityLabel={t("header.edit")}
          onPress={openEditDialog}
        />
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/trash.svg"
          accessibilityLabel={t("header.delete")}
          onPress={() => deleteDialogOpen.set(true)}
        />
      </View>
    </View>
  );
}

function MemberStrip() {
  const look = currentTheme;
  const members = computed(() => activeGroup()?.members ?? []);
  return (
    <View
      style={{
        paddingLeft: 16,
        paddingRight: 16,
        paddingTop: 6,
        paddingBottom: 6,
        borderBottomWidth: 1,
        borderBottomColor: look().palette.hair,
        display: "flex",
        flexDirection: "row",
        flexWrap: "wrap",
        alignItems: "center",
        gap: 6,
        flexShrink: 0,
      }}
    >
      <If when={members().length === 0}>
        <Text
          style={{
            fontSize: look().type.text_xsmall.size,
            lineHeight: look().type.text_xsmall.line_height,
            color: look().palette.faint,
          }}
        >
          {t("members.empty")}
        </Text>
      </If>
      <Each of={members()} key={(m: GroupMember) => m.id}>
        {(m: () => GroupMember) => {
          const active = computed(() => inspectedMemberId() === m().id);
          return (
            <BaseButton
              selected={active()}
              onPress={() => inspectedMemberId.set(active() ? null : m().id)}
              style={{
                paddingLeft: 8,
                paddingRight: 8,
                height: 24,
                borderRadius: 12,
                backgroundColor: active() ? look().palette.row_selected : look().palette.soft,
                cursor: "default",
                display: "flex",
                flexDirection: "row",
                alignItems: "center",
                gap: 6,
              }}
              hoverStyle={{
                backgroundColor: active() ? look().palette.row_selected : look().palette.row_hover,
              }}
            >
              <View
                style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: statusColor(m()) }}
              />
              <Text
                style={{
                  fontSize: look().type.text_xsmall.size,
                  lineHeight: look().type.text_xsmall.line_height,
                  color: look().palette.text,
                }}
              >
                {`@${m().alias}`}
              </Text>
              <If when={m().coordinator}>
                <Text
                  style={{
                    fontSize: look().type.small.size,
                    lineHeight: look().type.small.line_height,
                    color: look().palette.faint,
                  }}
                >
                  {t("members.coordinator")}
                </Text>
              </If>
            </BaseButton>
          );
        }}
      </Each>
    </View>
  );
}

function ApprovalBanner() {
  const look = currentTheme;
  const pending = computed(() => pendingApprovals(messages()));
  return (
    <If when={pending().length > 0}>
      <View
        style={{
          paddingLeft: 16,
          paddingRight: 16,
          paddingTop: 8,
          paddingBottom: 8,
          borderBottomWidth: 1,
          borderBottomColor: look().palette.hair,
          display: "flex",
          flexDirection: "column",
          gap: 6,
          flexShrink: 0,
        }}
      >
        <Each of={pending()} key={(item: any) => `${item.message.id}:${item.mention.member_id}`}>
          {(item: () => { message: GroupMessage; mention: GroupMention }) => (
            <View
              style={{
                display: "flex",
                flexDirection: "row",
                alignItems: "center",
                gap: 10,
              }}
            >
              <View
                style={{ width: 7, height: 7, borderRadius: 4, backgroundColor: look().palette.need }}
              />
              <Text
                style={{
                  flex: 1,
                  minWidth: 0,
                  fontSize: look().type.ui.size,
                  lineHeight: look().type.ui.line_height,
                  color: look().palette.text,
                  numberOfLines: 2,
                }}
              >
                {t("approval.title", {
                  from: item().message.sender_alias ?? "",
                  to: item().mention.alias,
                  seq: item().message.seq,
                })}
              </Text>
              <SmeltButton
                size="sm"
                label={t("approval.reject")}
                onPress={() => void decideMention(item().message.id, item().mention.member_id, false)}
              />
              <SmeltButton
                variant="primary"
                size="sm"
                label={t("approval.approve")}
                onPress={() => void decideMention(item().message.id, item().mention.member_id, true)}
              />
            </View>
          )}
        </Each>
      </View>
    </If>
  );
}

function mentionLabel(mention: GroupMention): string {
  const status = t(`mention_status.${mention.status}`);
  if (mention.status === "failed" && mention.reason) return `@${mention.alias} · ${status}：${mention.reason}`;
  if (mention.status === "skipped" && mention.reason) {
    return `@${mention.alias} · ${t(`skip_reason.${mention.reason}`)}`;
  }
  return `@${mention.alias} · ${status}`;
}

function MessageRow(props: { msg: () => GroupMessage }) {
  const look = currentTheme;
  const m = props.msg;
  const fromUser = computed(() => m().sender_member_id == null);
  return (
    <View
      style={{
        paddingLeft: 14,
        paddingRight: 14,
        paddingTop: 10,
        paddingBottom: 10,
        borderRadius: look().radius.row,
        backgroundColor: fromUser() ? look().palette.soft : "transparent",
        display: "flex",
        flexDirection: "column",
        gap: 6,
      }}
    >
      <View style={{ display: "flex", flexDirection: "row", alignItems: "center", gap: 8 }}>
        <Text
          style={{
            fontSize: look().type.ui_medium.size,
            lineHeight: look().type.ui_medium.line_height,
            fontWeight: look().type.ui_medium.weight,
            color: look().palette.text,
          }}
        >
          {fromUser() ? t("timeline.you") : `@${m().sender_alias ?? "?"}`}
        </Text>
        <Text
          style={{
            fontSize: look().type.small.size,
            lineHeight: look().type.small.line_height,
            color: look().palette.faint,
          }}
        >
          {`#${m().seq} · ${formatShortTime(m().created_at_ms)}`}
        </Text>
      </View>
      <SmeltMarkdown markdown={m().content} cwd={activeGroup()?.project_root ?? null} machine={null} />
      <If when={m().mentions.length > 0}>
        <View style={{ display: "flex", flexDirection: "row", flexWrap: "wrap", gap: 10 }}>
          <Each of={m().mentions} key={(mention: GroupMention) => mention.member_id}>
            {(mention: () => GroupMention) => {
              const color = computed(() => {
                switch (mention().status) {
                  case "delivered":
                    return look().palette.ok;
                  case "pending_approval":
                    return look().palette.need;
                  case "failed":
                  case "rejected":
                    return look().palette.bad;
                  default:
                    return look().palette.faint;
                }
              });
              return (
                <Text
                  style={{
                    fontSize: look().type.small.size,
                    lineHeight: look().type.small.line_height,
                    color: color(),
                  }}
                >
                  {mentionLabel(mention())}
                </Text>
              );
            }}
          </Each>
        </View>
      </If>
    </View>
  );
}

function Composer() {
  const look = currentTheme;
  const suggestions = computed(() => {
    const prefix = activeMentionPrefix(composerText());
    if (prefix == null) return [];
    return (activeGroup()?.members ?? []).filter((m) => m.alias.startsWith(prefix)).slice(0, 6);
  });
  const hint = computed(() => {
    const group = activeGroup();
    if (!group || group.members.length === 0) return t("composer.hint_no_members");
    const coordinator = group.members.find((m) => m.coordinator);
    return coordinator
      ? t("composer.hint_coordinator", { alias: coordinator.alias })
      : t("composer.hint_mention");
  });
  return (
    <View
      style={{
        paddingLeft: 16,
        paddingRight: 16,
        paddingTop: 10,
        paddingBottom: 14,
        borderTopWidth: 1,
        borderTopColor: look().palette.hair,
        display: "flex",
        flexDirection: "column",
        gap: 8,
        flexShrink: 0,
      }}
    >
      <If when={suggestions().length > 0}>
        <View style={{ display: "flex", flexDirection: "row", flexWrap: "wrap", gap: 6 }}>
          <Each of={suggestions()} key={(m: GroupMember) => m.id}>
            {(m: () => GroupMember) => (
              <SmeltButton variant="secondary" size="xs" label={`@${m().alias}`} onPress={() => insertMention(m().alias)} />
            )}
          </Each>
        </View>
      </If>
      <TextInputField
        value={composerText()}
        placeholder={t("composer.placeholder")}
        multiline={true}
        onChange={(value) => composerText.set(value)}
        onSubmit={() => void sendGroupMessage()}
      />
      <View
        style={{
          display: "flex",
          flexDirection: "row",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
        }}
      >
        <Text
          style={{
            flex: 1,
            minWidth: 0,
            fontSize: look().type.text_xsmall.size,
            lineHeight: look().type.text_xsmall.line_height,
            color: look().palette.faint,
            numberOfLines: 1,
          }}
        >
          {hint()}
        </Text>
        <SmeltButton
          variant="primary"
          size="sm"
          icon="icons/arrow-up.svg"
          label={t("composer.send")}
          disabled={sending() || composerText().trim().length === 0}
          onPress={() => void sendGroupMessage()}
        />
      </View>
    </View>
  );
}

function MemberDrawer() {
  const look = currentTheme;
  const member = computed(() => {
    const id = inspectedMemberId();
    return (activeGroup()?.members ?? []).find((m) => m.id === id) ?? null;
  });
  return (
    <If when={member() != null}>
      <View
        style={{
          width: 400,
          flexShrink: 0,
          height: "100%",
          borderLeftWidth: 1,
          borderLeftColor: look().palette.hair,
          display: "flex",
          flexDirection: "column",
        }}
      >
        <View
          style={{
            padding: 10,
            borderBottomWidth: 1,
            borderBottomColor: look().palette.hair,
            display: "flex",
            flexDirection: "row",
            alignItems: "center",
            gap: 6,
            flexShrink: 0,
          }}
        >
          <View style={{ flex: 1, minWidth: 0, display: "flex", flexDirection: "column", gap: 2 }}>
            <Text
              style={{
                fontSize: look().type.ui_medium.size,
                lineHeight: look().type.ui_medium.line_height,
                fontWeight: look().type.ui_medium.weight,
                color: look().palette.text,
                numberOfLines: 1,
              }}
            >
              {`@${member()!.alias}`}
            </Text>
            <Text
              style={{
                fontSize: look().type.text_xsmall.size,
                lineHeight: look().type.text_xsmall.line_height,
                color: look().palette.faint,
                numberOfLines: 1,
              }}
            >
              {member()!.role || (member()!.owned ? t("drawer.owned") : t("drawer.linked"))}
            </Text>
          </View>
          <SmeltButton
            variant="quiet"
            size="sm"
            label={member()!.coordinator ? t("drawer.unset_coordinator") : t("drawer.set_coordinator")}
            onPress={() => void setCoordinator(member()!, !member()!.coordinator)}
          />
          <SmeltButton
            variant="danger-quiet"
            size="sm"
            label={t("drawer.remove")}
            onPress={() => void removeMember(member()!)}
          />
          <SmeltButton
            variant="quiet"
            size="sm"
            icon="icons/close.svg"
            accessibilityLabel={t("drawer.close")}
            onPress={() => inspectedMemberId.set(null)}
          />
        </View>
        <SmeltConversation
          machine={null}
          sessionId={member()!.session_id}
          embedded={true}
          active={viewShown(MAIN_VIEW)}
          reuseKey={`group-member:${member()!.session_id}`}
          style={{ flex: 1, minHeight: 0, width: "100%" }}
        />
      </View>
    </If>
  );
}

function CreateGroupDialog() {
  return (
    <SmeltDialog
      open={createDialogOpen()}
      accessibilityLabel={t("dialog.create_title")}
      onOpenChange={({ open }: { open: boolean }) => {
        if (!open) createDialogOpen.set(false);
      }}
      class={`m-auto ${DIALOG_SURFACE_CLASS} p-4`}
      style={{ width: 420, gap: 12 }}
    >
      <DialogTitle text={t("dialog.create_title")} />
      <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
        <FieldLabel text={t("dialog.group_title_label")} />
        <TextInputField
          value={createTitle()}
          placeholder={t("dialog.group_title_placeholder")}
          onChange={(value) => createTitle.set(value)}
          onSubmit={() => void submitCreateGroup()}
        />
      </View>
      <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
        <FieldLabel text={t("dialog.group_desc_label")} />
        <TextInputField
          value={createDescription()}
          placeholder={t("dialog.group_desc_placeholder")}
          multiline={true}
          onChange={(value) => createDescription.set(value)}
        />
      </View>
      <If when={openProjects().length > 0}>
        <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
          <FieldLabel text={t("dialog.project_label")} />
          <View style={{ display: "flex", flexDirection: "row", flexWrap: "wrap", gap: 6 }}>
            <Each of={openProjects()} key={(project: any) => project.root}>
              {(project: () => { root: string; label: string }) => (
                <SmeltButton
                  variant={createProjectRoot() === project().root ? "secondary" : "quiet"}
                  selected={createProjectRoot() === project().root}
                  size="sm"
                  label={project().label}
                  tooltip={project().root}
                  onPress={() => createProjectRoot.set(project().root)}
                />
              )}
            </Each>
          </View>
        </View>
      </If>
      <ErrorLine text={createError()} />
      <DialogActions
        confirm={t("dialog.create_confirm")}
        busy={createBusy()}
        onCancel={() => createDialogOpen.set(false)}
        onConfirm={() => void submitCreateGroup()}
      />
    </SmeltDialog>
  );
}

function EditGroupDialog() {
  return (
    <SmeltDialog
      open={editDialogOpen()}
      accessibilityLabel={t("dialog.edit_title")}
      onOpenChange={({ open }: { open: boolean }) => {
        if (!open) editDialogOpen.set(false);
      }}
      class={`m-auto ${DIALOG_SURFACE_CLASS} p-4`}
      style={{ width: 420, gap: 12 }}
    >
      <DialogTitle text={t("dialog.edit_title")} />
      <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
        <FieldLabel text={t("dialog.group_title_label")} />
        <TextInputField
          value={editTitle()}
          onChange={(value) => editTitle.set(value)}
          onSubmit={() => void submitEditGroup()}
        />
      </View>
      <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
        <FieldLabel text={t("dialog.group_desc_label")} />
        <TextInputField
          value={editDescription()}
          placeholder={t("dialog.group_desc_placeholder")}
          multiline={true}
          onChange={(value) => editDescription.set(value)}
        />
      </View>
      <ErrorLine text={editError()} />
      <DialogActions
        confirm={t("dialog.save")}
        busy={editBusy()}
        onCancel={() => editDialogOpen.set(false)}
        onConfirm={() => void submitEditGroup()}
      />
    </SmeltDialog>
  );
}

function AddMemberDialog() {
  const look = currentTheme;
  const linkable = computed(() => linkableSessions().slice(0, 8));
  return (
    <SmeltDialog
      open={addMemberDialogOpen()}
      accessibilityLabel={t("dialog.add_member_title")}
      onOpenChange={({ open }: { open: boolean }) => {
        if (!open) addMemberDialogOpen.set(false);
      }}
      class={`m-auto ${DIALOG_SURFACE_CLASS} p-4`}
      style={{ width: 440, gap: 12 }}
    >
      <DialogTitle text={t("dialog.add_member_title")} />
      <View style={{ display: "flex", flexDirection: "row", gap: 6 }}>
        <SmeltButton
          variant={addMemberSource() === "new" ? "secondary" : "quiet"}
          selected={addMemberSource() === "new"}
          size="sm"
          label={t("dialog.source_new")}
          onPress={() => addMemberSource.set("new")}
        />
        <SmeltButton
          variant={addMemberSource() === "existing" ? "secondary" : "quiet"}
          selected={addMemberSource() === "existing"}
          size="sm"
          label={t("dialog.source_existing")}
          onPress={() => addMemberSource.set("existing")}
        />
      </View>

      <If when={addMemberSource() === "new"}>
        <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
          <FieldLabel text={t("dialog.agent_label")} />
          <View style={{ display: "flex", flexDirection: "row", flexWrap: "wrap", gap: 6 }}>
            <Each of={availableAgents()} key={(agent: any) => agent.id}>
              {(agent: () => any) => (
                <SmeltButton
                  variant={addMemberAgent() === agent().id ? "secondary" : "quiet"}
                  selected={addMemberAgent() === agent().id}
                  size="sm"
                  label={agent().label}
                  onPress={() => addMemberAgent.set(agent().id)}
                />
              )}
            </Each>
          </View>
        </View>
      </If>

      <If when={addMemberSource() === "existing"}>
        <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
          <FieldLabel text={t("dialog.session_label")} />
          <If when={linkable().length === 0}>
            <Text
              style={{
                fontSize: look().type.text_xsmall.size,
                lineHeight: look().type.text_xsmall.line_height,
                color: look().palette.faint,
              }}
            >
              {t("dialog.no_linkable_sessions")}
            </Text>
          </If>
          <View style={{ display: "flex", flexDirection: "column", alignItems: "flex-start", gap: 4 }}>
            <Each of={linkable()} key={(s: any) => s.session_id}>
              {(s: () => any) => (
                <SmeltButton
                  variant={addMemberSessionId() === s().session_id ? "secondary" : "quiet"}
                  selected={addMemberSessionId() === s().session_id}
                  size="sm"
                  label={s().title}
                  onPress={() => addMemberSessionId.set(s().session_id)}
                />
              )}
            </Each>
          </View>
        </View>
      </If>

      <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
        <FieldLabel text={t("dialog.alias_label")} />
        <TextInputField
          value={addMemberAlias()}
          placeholder={t("dialog.alias_placeholder")}
          onChange={(value) => addMemberAlias.set(value)}
        />
      </View>
      <View style={{ display: "flex", flexDirection: "column", gap: 4 }}>
        <FieldLabel text={t("dialog.role_label")} />
        <TextInputField
          value={addMemberRole()}
          placeholder={t("dialog.role_placeholder")}
          onChange={(value) => addMemberRole.set(value)}
        />
      </View>
      <View
        style={{
          display: "flex",
          flexDirection: "row",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 10,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, display: "flex", flexDirection: "column", gap: 2 }}>
          <Text style={{ fontSize: look().type.ui.size, color: look().palette.text }}>
            {t("dialog.coordinator_label")}
          </Text>
          <Text style={{ fontSize: look().type.text_xsmall.size, color: look().palette.faint }}>
            {t("dialog.coordinator_hint")}
          </Text>
        </View>
        <SmeltSwitch
          checked={addMemberCoordinator()}
          accessibilityLabel={t("dialog.coordinator_label")}
          onChange={(checked: boolean) => addMemberCoordinator.set(checked)}
        />
      </View>
      <ErrorLine text={addMemberError()} />
      <DialogActions
        confirm={t("dialog.add_member_confirm")}
        busy={addMemberBusy()}
        onCancel={() => addMemberDialogOpen.set(false)}
        onConfirm={() => void submitAddMember()}
      />
    </SmeltDialog>
  );
}

function DeleteGroupDialog() {
  const look = currentTheme;
  return (
    <SmeltDialog
      open={deleteDialogOpen()}
      role="alertdialog"
      accessibilityLabel={t("dialog.delete_title")}
      onOpenChange={({ open }: { open: boolean }) => {
        if (!open) deleteDialogOpen.set(false);
      }}
      class={`m-auto ${DIALOG_SURFACE_CLASS} p-4`}
      style={{ width: 420, gap: 12 }}
    >
      <DialogTitle text={t("dialog.delete_title", { title: activeGroup()?.title ?? "" })} />
      <Text
        style={{
          fontSize: look().type.ui.size,
          lineHeight: look().type.ui.line_height,
          color: look().palette.muted,
        }}
      >
        {t("dialog.delete_body")}
      </Text>
      <DialogActions
        confirm={t("dialog.delete_confirm")}
        busy={deleteBusy()}
        danger={true}
        onCancel={() => deleteDialogOpen.set(false)}
        onConfirm={() => void confirmDeleteActiveGroup()}
      />
    </SmeltDialog>
  );
}

function EmptyState() {
  const look = currentTheme;
  return (
    <View
      style={{
        flex: 1,
        display: "flex",
        flexDirection: "column",
        alignItems: "center",
        justifyContent: "center",
        gap: 10,
        padding: 24,
      }}
    >
      <SmeltIcon path="icons/messages-square.svg" size={24} color={look().palette.faint} />
      <Text style={{ fontSize: look().type.ui_medium.size, color: look().palette.text }}>
        {t("list.empty")}
      </Text>
      <Text style={{ fontSize: look().type.text_xsmall.size, color: look().palette.faint }}>
        {t("list.empty_hint")}
      </Text>
      <SmeltButton
        variant="primary"
        size="sm"
        icon="icons/plus.svg"
        label={t("list.new")}
        onPress={() => openCreateDialog(null)}
      />
    </View>
  );
}

export function main() {
  const look = currentTheme;
  return (
    <View
      style={{
        flex: 1,
        width: "100%",
        height: "100%",
        minWidth: 0,
        minHeight: 0,
        display: "flex",
        flexDirection: "row",
      }}
    >
      <GroupListColumn />
      <View style={{ flex: 1, minWidth: 0, minHeight: 0, display: "flex", flexDirection: "column" }}>
        <If when={pageError() != null}>
          <View
            style={{
              paddingLeft: 16,
              paddingRight: 12,
              paddingTop: 6,
              paddingBottom: 6,
              borderBottomWidth: 1,
              borderBottomColor: look().palette.hair,
              display: "flex",
              flexDirection: "row",
              alignItems: "center",
              gap: 8,
              flexShrink: 0,
            }}
          >
            <Text
              style={{
                flex: 1,
                minWidth: 0,
                fontSize: look().type.text_xsmall.size,
                color: look().palette.bad,
              }}
            >
              {pageError() ?? ""}
            </Text>
            <SmeltButton
              variant="quiet"
              size="sm"
              icon="icons/close.svg"
              accessibilityLabel={t("drawer.close")}
              onPress={clearError}
            />
          </View>
        </If>
        <If when={activeGroup() != null} else={<EmptyState />}>
          <GroupHeader />
          <MemberStrip />
          <ApprovalBanner />
          <Scroll style={{ flex: 1, minHeight: 0, width: "100%" }}>
            <View
              style={{
                width: "100%",
                maxWidth: 768,
                marginLeft: "auto",
                marginRight: "auto",
                paddingLeft: 20,
                paddingRight: 20,
                paddingTop: 14,
                paddingBottom: 20,
                display: "flex",
                flexDirection: "column",
                gap: 10,
              }}
            >
              <If when={hasMoreMessages()}>
                <View style={{ display: "flex", flexDirection: "row", justifyContent: "center" }}>
                  <SmeltButton
                    variant="quiet"
                    size="sm"
                    disabled={loadingMessages()}
                    label={t("timeline.load_earlier")}
                    onPress={() => void loadEarlierMessages()}
                  />
                </View>
              </If>
              <If when={messages().length === 0 && !loadingMessages()}>
                <Text style={{ fontSize: look().type.ui.size, color: look().palette.faint, paddingTop: 12 }}>
                  {t("timeline.empty")}
                </Text>
              </If>
              <Each of={messages()} key={(m: GroupMessage) => m.id}>
                {(m: () => GroupMessage) => <MessageRow msg={m} />}
              </Each>
            </View>
          </Scroll>
          <Composer />
        </If>
      </View>
      <MemberDrawer />
      <CreateGroupDialog />
      <EditGroupDialog />
      <AddMemberDialog />
      <DeleteGroupDialog />
    </View>
  );
}

export default main;
