// 设置里的「Agent」页：本机 Agent CLI、Hooks、自定义 Agent、项目「+」新建菜单启动项。

import { cleanup, computed, Text, View } from "nsh";
import {
  locale,
  SmeltButton,
  SmeltInput,
  SmeltMenuItem,
  SmeltMenuSeparator,
  SmeltPageScroll,
  SmeltSection,
  t,
} from "smelt/sdk";

import {
  cliExecutableForAgent,
  isCliExecutableAvailable,
  launchEntryIsBuiltin,
  profileKindMeta,
  validateProfile,
} from "../model.js";
import {
  addLaunchEntry,
  addProfile,
  agentHostsSignal,
  catalog,
  cliCheckedAt,
  cliDiagnostics,
  cliInstalling,
  cliInstallResult,
  cliRefreshing,
  currentTheme,
  ensureSettingsInitialized,
  flushAllSettingsDrafts,
  flushLaunchEdits,
  flushProfileDraft,
  getProfileDraft,
  hooksBusy,
  hooksStatus,
  hostSettings,
  hostUnavailable,
  installCli,
  launchError,
  launchRows,
  LaunchRowState,
  profileDrafts,
  refreshCli,
  removeLaunchEntry,
  removeProfile,
  setHooks,
  setProfileKind,
  updateLaunchRow,
  updateProfileDraft,
} from "./state.ts";
import { DropdownButton } from "./ui.tsx";

function StatusDot(props: { size: number; color: string }) {
  return (
    <View
      class="rounded-full"
      style={{
        width: props.size,
        height: props.size,
        backgroundColor: props.color,
        flexShrink: 0,
      }}
    />
  );
}

// ---- 本机 Agent CLI ----

function CliSectionContent() {
  const look = currentTheme;
  const busy = () => cliRefreshing() || cliInstalling() != null;
  const checkedText = () => {
    const stamp = cliCheckedAt();
    return stamp ? t("cli.checked_at", { time: stamp }) : t("cli.never_checked");
  };

  const rows = computed(() => {
    const diag = cliDiagnostics();
    if (!diag) return [];
    const out: Array<{ agent: any; executable: any }> = [];
    for (const agent of catalog().conversation_agents) {
      const executable = cliExecutableForAgent(diag, agent.id);
      if (executable) {
        out.push({ agent, executable });
      }
    }
    return out;
  });

  return (
    <View
      class="border-b border-b-border"
      style={{
        padding: 14,
        gap: 12,
      }}
    >
      <View
        style={{
          flexDirection: "row",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
        }}
      >
        <Text
          class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
        >
          {checkedText()}
        </Text>
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/refresh.svg"
          loading={cliRefreshing()}
          disabled={busy()}
          tooltip={t("cli.refresh")}
          onPress={refreshCli}
        />
      </View>

      <If
        when={cliDiagnostics() != null}
        else={
          <Text
            class="text-(length:--type-ui) leading-(--leading-ui) text-muted-foreground"
          >
            {cliRefreshing() ? t("cli.detecting") : t("cli.no_status")}
          </Text>
        }
      >
        <Each of={rows()} key={(r: any) => r.agent.id}>
          {(row: () => { agent: any; executable: any }) => {
            const avail = () => isCliExecutableAvailable(row().executable);
            const statusText = () => {
              const ex = row().executable;
              if (!avail()) return t("cli.not_installed");
              if (ex.error) return t("cli.detect_failed", { error: ex.error });
              return ex.version || t("cli.installed_no_version");
            };
            const statusColor = () => {
              const p = look().palette;
              // 没装是常态（用不着的智能体），不算错；装了却探测失败才是错。
              if (!avail()) return p.muted;
              if (row().executable.error) return p.bad;
              return p.ok;
            };
            const pathText = () => row().executable.path || t("cli.not_on_path");
            const installingThis = () => cliInstalling() === row().agent.id;

            return (
              <View
                style={{
                  flexDirection: "row",
                  alignItems: "center",
                  gap: 12,
                }}
              >
                <Text
                  class="text-(length:--type-ui) leading-(--leading-ui) text-foreground"
                  style={{
                    width: 102,
                    flexShrink: 0,
                    numberOfLines: 1,
                  }}
                >
                  {row().agent.label}
                </Text>
                <View
                  style={{
                    flex: 1,
                    minWidth: 0,
                    gap: 2,
                  }}
                >
                  <Text
                    class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall)"
                    style={{
                      color: statusColor(),
                      numberOfLines: 1,
                    }}
                  >
                    {statusText()}
                  </Text>
                  <Text
                    class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
                    style={{
                      numberOfLines: 1,
                    }}
                  >
                    {pathText()}
                  </Text>
                </View>
                <If when={!avail()}>
                  <SmeltButton
                    size="sm"
                    icon="icons/plus.svg"
                    label={installingThis() ? t("cli.installing") : t("cli.install")}
                    loading={installingThis()}
                    disabled={busy()}
                    tooltip={t("cli.install_tooltip", { agent: row().agent.label })}
                    onPress={() => installCli(row().agent.id, row().agent.label)}
                  />
                </If>
              </View>
            );
          }}
        </Each>
      </If>

      <If when={cliInstallResult() != null}>
        <Text
          class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall)"
          style={{
            color: cliInstallResult()?.failed ? look().palette.bad : look().palette.ok,
          }}
        >
          {cliInstallResult()?.message ?? ""}
        </Text>
      </If>
    </View>
  );
}

// ---- Agent Hooks ----

function HooksSectionContent() {
  const look = currentTheme;
  const status = () => hooksStatus();
  const busy = () => hooksBusy();

  const allInstalled = computed(() => {
    const s = status();
    return Boolean(s && s.providers.length > 0 && s.providers.every((p) => p.installed));
  });

  // 仅当至少一个 provider 已接入或本机 hooks_enabled 为 true 时才显示「移除」按钮
  const showRemove = computed(() => {
    agentHostsSignal();
    const s = status();
    const anyInstalled = Boolean(s?.providers?.some((p) => p.installed));
    const hooksEnabled = hostSettings(null)?.hooks_enabled === true;
    return anyInstalled || hooksEnabled;
  });

  return (
    <View
      style={{
        padding: 14,
        gap: 10,
      }}
    >
      <View
        style={{
          flexDirection: "row",
          alignItems: "center",
          gap: 12,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <Text
            class="text-(length:--type-ui) leading-(--leading-ui) text-foreground"
          >
            Hooks
          </Text>
          <Text
            class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
          >
            {t("hooks.description")}
          </Text>
        </View>
        <View style={{ flexDirection: "row", alignItems: "center", gap: 6 }}>
          <If when={showRemove()}>
            <SmeltButton
              variant="quiet"
              size="sm"
              label={t("hooks.remove")}
              disabled={busy()}
              onPress={() => setHooks(false)}
            />
          </If>
          <SmeltButton
            size="sm"
            label={allInstalled() ? t("hooks.reinstall") : t("hooks.install")}
            disabled={busy()}
            onPress={() => setHooks(true)}
          />
        </View>
      </View>

      <If
        when={status() != null}
        else={
          <Text
            class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
          >
            {t("hooks.loading")}
          </Text>
        }
      >
        <View
          style={{
            flexDirection: "row",
            flexWrap: "wrap",
            gap: 12,
          }}
        >
          <Each
            of={status()?.providers ?? []}
            key={(p: { label: string }) => p.label}
          >
            {(provider: () => { label: string; installed: boolean }) => (
              <View
                style={{
                  flexDirection: "row",
                  alignItems: "center",
                  gap: 5,
                }}
              >
                <StatusDot
                  size={6}
                  color={provider().installed ? look().palette.ok : look().palette.muted}
                />
                <Text
                  class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-foreground"
                >
                  {provider().label}
                </Text>
                <Text
                  class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
                >
                  {provider().installed ? t("hooks.connected") : t("hooks.not_connected")}
                </Text>
              </View>
            )}
          </Each>
        </View>
      </If>

      <If when={Boolean(status()?.notify_path)}>
        <Text
          class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) font-mono text-muted-foreground"
        >
          {`smelt-notify: ${status()?.notify_path ?? ""}`}
        </Text>
      </If>
    </View>
  );
}

// ---- 自定义 Agent ----

function ProfileRowCell(props: { profile: () => any }) {
  const look = currentTheme;
  const agents = () => catalog().conversation_agents;

  const draft = () => {
    profileDrafts();
    return getProfileDraft(props.profile());
  };

  const kindMeta = () => profileKindMeta(props.profile().kind_id, agents());

  const kindLabel = () => {
    const m = kindMeta();
    if (!m) return t("profile.kind_unknown", { id: props.profile().kind_id });
    if (m.isCustom) return t("profile.kind_generic");
    return t("profile.kind_based", { agent: m.short_label });
  };

  const commandPlaceholder = () => {
    const m = kindMeta();
    if (!m || m.isCustom) return t("profile.command_placeholder");
    return t("profile.command_inherit_placeholder", { agent: m.label });
  };

  const problem = () => {
    const d = draft();
    if (d.envError) return d.envError;
    return validateProfile(props.profile(), agents(), t);
  };

  const captionStyle = () => ({
    width: 76,
    flexShrink: 0,
    color: look().palette.muted,
    fontSize: look().type.text_xsmall.size,
    lineHeight: look().type.text_xsmall.line_height,
  });

  return (
    <View
      class="border-b border-b-border"
      style={{
        padding: 14,
        gap: 8,
      }}
    >
      {/* 第一行：类型下拉 + 名称 + 删除 */}
      <View
        style={{
          flexDirection: "row",
          alignItems: "center",
          gap: 8,
        }}
      >
        <View style={{ width: 152, flexShrink: 0 }}>
          <DropdownButton label={kindLabel()} small={true} fill={true} minWidth={184}>
            <SmeltMenuItem
              label={t("profile.kind_generic")}
              checked={props.profile().kind_id === "custom"}
              onSelect={() => setProfileKind(props.profile().id, "custom")}
            />
            <SmeltMenuSeparator />
            <Each of={agents()} key={(a: any) => a.id}>
              {(agent: () => any) => (
                <SmeltMenuItem
                  label={t("profile.kind_based", { agent: agent().label })}
                  checked={props.profile().kind_id === agent().id}
                  onSelect={() => setProfileKind(props.profile().id, agent().id)}
                />
              )}
            </Each>
          </DropdownButton>
        </View>
        <View style={{ flex: 1, minWidth: 0 }}>
          <SmeltInput
            value={draft().label}
            placeholder={t("profile.label_placeholder")}
            accessibilityLabel={t("profile.label_placeholder")}
            onChange={({ value }: { value: string }) =>
              updateProfileDraft(props.profile().id, { label: value })
            }
            onBlur={() => flushProfileDraft(props.profile().id)}
          />
        </View>
        <SmeltButton
          variant="quiet"
          size="sm"
          icon="icons/close.svg"
          tooltip={t("profile.delete")}
          onPress={() => removeProfile(props.profile().id)}
        />
      </View>

      {/* 启动命令 */}
      <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
        <Text style={captionStyle()}>{t("profile.command")}</Text>
        <View style={{ flex: 1, minWidth: 0 }}>
          <SmeltInput
            value={draft().command}
            placeholder={commandPlaceholder()}
            accessibilityLabel={t("profile.command")}
            onChange={({ value }: { value: string }) =>
              updateProfileDraft(props.profile().id, { command: value })
            }
            onBlur={() => flushProfileDraft(props.profile().id)}
            mono
          />
        </View>
      </View>

      {/* 环境变量 */}
      <View style={{ flexDirection: "row", alignItems: "flex-start", gap: 8 }}>
        <View style={{ paddingTop: 4 }}>
          <Text style={captionStyle()}>{t("profile.env")}</Text>
        </View>
        <View style={{ flex: 1, minWidth: 0 }}>
          <SmeltInput
            multiline={true}
            value={draft().envText}
            placeholder={t("profile.env_placeholder")}
            accessibilityLabel={t("profile.env")}
            onChange={({ value }: { value: string }) =>
              updateProfileDraft(props.profile().id, { envText: value })
            }
            onBlur={() => flushProfileDraft(props.profile().id)}
            size="sm"
            mono
            class="min-h-10 max-h-40"
          />
        </View>
      </View>

      {/* 数据目录（仅当底层 agent 支持 config_dir_env_var 时显示） */}
      <If when={Boolean(kindMeta()?.config_dir_env_var)}>
        <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
          <Text style={captionStyle()}>{t("profile.dir")}</Text>
          <View style={{ flex: 1, minWidth: 0 }}>
            <SmeltInput
              value={draft().workspace_dir}
              placeholder={t("profile.dir_placeholder")}
              accessibilityLabel={t("profile.dir")}
              onChange={({ value }: { value: string }) =>
                updateProfileDraft(props.profile().id, { workspace_dir: value })
              }
              onBlur={() => flushProfileDraft(props.profile().id)}
              mono
            />
          </View>
          <Text
            class="shrink-0 text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) font-mono text-muted-foreground"
          >
            {kindMeta()?.config_dir_env_var ?? ""}
          </Text>
        </View>
      </If>

      {/* 校验提示 */}
      <If when={problem() != null}>
        <Text
          class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-bad"
        >
          {problem() ?? ""}
        </Text>
      </If>
    </View>
  );
}

function CustomAgentsSection() {
  const look = currentTheme;
  const localSettings = computed(() => {
    locale();
    agentHostsSignal();
    return hostSettings(null);
  });
  const profiles = computed(() => localSettings()?.profiles ?? []);
  const unavailable = computed(() => {
    agentHostsSignal();
    return hostUnavailable(null);
  });

  return (
    <SmeltSection cardStyle={{ paddingVertical: 0 }}
      title={t("settings.custom_agents")}
      description={t("profile.section_description")}
    >
      <If
        when={localSettings() != null}
        else={
          <View style={{ padding: 14 }}>
            <Text
              class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
            >
              {unavailable() ?? t("profile.loading")}
            </Text>
          </View>
        }
      >
        <Each of={profiles()} key={(p: any) => p.id}>
          {(profile: () => any) => <ProfileRowCell profile={profile} />}
        </Each>
        <View style={{ padding: 14, flexDirection: "row" }}>
          <SmeltButton
            size="sm"
            icon="icons/plus.svg"
            label={t("profile.add")}
            onPress={addProfile}
          />
        </View>
      </If>
    </SmeltSection>
  );
}

// ---- 项目「+」新建菜单启动项 ----

function LaunchMenuSection() {
  const look = currentTheme;
  const rows = () => launchRows();
  const terminalIds = () => catalog().terminal_agent_ids;

  return (
    <SmeltSection cardStyle={{ paddingVertical: 0 }}
      title={t("settings.new_menu")}
      description={t("launch.section_description")}
    >
      <If
        when={rows() != null}
        else={
          <View style={{ padding: 14 }}>
            <Text
              class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
            >
              {launchError()
                ? t("launch.load_failed", { error: launchError() ?? "" })
                : t("launch.loading")}
            </Text>
          </View>
        }
      >
        <View
          class="border-b border-b-border"
          style={{
            padding: 14,
            gap: 8,
          }}
        >
          {/* 表头 */}
          <View style={{ flexDirection: "row", alignItems: "center", gap: 8 }}>
            <Text
              class="text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
              style={{
                width: 140,
                flexShrink: 0,
              }}
            >
              {t("launch.name_column")}
            </Text>
            <Text
              class="min-w-0 flex-1 text-(length:--type-text-xsmall) leading-(--leading-text-xsmall) text-muted-foreground"
            >
              {t("launch.command_column")}
            </Text>
            <View style={{ width: 24, flexShrink: 0 }} />
          </View>

          <Each of={rows() ?? []} key={(r: LaunchRowState) => r.uid}>
            {(row: () => LaunchRowState) => {
              const removable = () => !launchEntryIsBuiltin(row(), terminalIds());
              return (
                <View
                  style={{
                    flexDirection: "row",
                    alignItems: "center",
                    gap: 8,
                  }}
                >
                  <SmeltInput
                    class="w-35 shrink-0"
                    value={row().label}
                    placeholder={t("launch.label_placeholder")}
                    accessibilityLabel={t("launch.name_column")}
                    onChange={({ value }: { value: string }) =>
                      updateLaunchRow(row().uid, { label: value })
                    }
                    onBlur={flushLaunchEdits}
                  />
                  <SmeltInput
                    class="flex-1 min-w-0"
                    value={row().command}
                    placeholder={t("launch.command_placeholder")}
                    accessibilityLabel={t("launch.command_column")}
                    onChange={({ value }: { value: string }) =>
                      updateLaunchRow(row().uid, { command: value })
                    }
                    onBlur={flushLaunchEdits}
                    mono
                  />
                  <If
                    when={removable()}
                    else={<View style={{ width: 24, height: 24, flexShrink: 0 }} />}
                  >
                    <SmeltButton
                      variant="quiet"
                      size="sm"
                      icon="icons/close.svg"
                      tooltip={t("launch.delete")}
                      onPress={() => removeLaunchEntry(row().uid)}
                    />
                  </If>
                </View>
              );
            }}
          </Each>
        </View>

        <View style={{ padding: 14, flexDirection: "row" }}>
          <SmeltButton
            size="sm"
            icon="icons/plus.svg"
            label={t("launch.add")}
            onPress={addLaunchEntry}
          />
        </View>
      </If>
    </SmeltSection>
  );
}

// ---- 设置页根视图 ----

export function AgentSettingsView() {
  ensureSettingsInitialized();
  cleanup(() => {
    flushAllSettingsDrafts();
  });

  return (
    <SmeltPageScroll>
      <SmeltSection cardStyle={{ paddingVertical: 0 }} title={t("settings.local_agents")}>
        <CliSectionContent />
        <HooksSectionContent />
      </SmeltSection>

      <CustomAgentsSection />
      <LaunchMenuSection />
    </SmeltPageScroll>
  );
}
