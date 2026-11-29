import { Scroll, signal, Text, View } from "nsh";
import { SmeltButton, SmeltPopover, SmeltRow } from "smelt/sdk";
import { ct } from "./i18n.ts";

export function ProviderPopover(props: {
  options: () => any[];
  currentKey: () => string;
  label: () => string;
  allowed: () => boolean;
  pending: () => boolean;
  error: () => string | null;
  onSelect: (target: string) => void;
}) {
  const open = signal(false);
  return (
    <View style={{ minWidth: 0 }}>
      <SmeltPopover
        open={open()}
        onOpenChange={({ open: next }: any) => open.set(Boolean(next))}
        placement="top"
        align="start"
        offset={8}
        popupClass="rounded-xl border border-border bg-popover p-2 shadow-md"
        popupStyle={{ width: 300 }}
        trigger={
          <SmeltButton
            variant="quiet"
            shape="pill"
            disabled={!props.allowed() || props.options().length === 0}
            tooltip={props.allowed() ? ct("provider.switch") : ct("provider.idle")}
            label={props.pending() ? ct("provider.switching") : props.label()}
          />
        }
      >
        <Text class="text-(length:--type-text-xsmall) text-muted-foreground" style={{ padding: 8 }}>
          {ct("provider.context")}
        </Text>
        <Scroll style={{ maxHeight: 264 }}>
          <View role="listbox" accessibilityLabel={ct("provider.switch")}>
            <Each of={props.options()}>
              {(option) => (
                <SmeltRow
                  role="option"
                  selected={option().id === props.currentKey()}
                  accessibilityLabel={option().label}
                  onPress={() => {
                    const target = option().id;
                    open.set(false);
                    props.onSelect(target);
                  }}
                  style={{ padding: 8 }}
                >
                  <Text class="text-(length:--type-ui) text-foreground">{option().label}</Text>
                </SmeltRow>
              )}
            </Each>
          </View>
        </Scroll>
      </SmeltPopover>
      <If when={Boolean(props.error())}>
        <Text class="text-(length:--type-text-xsmall) text-destructive" style={{ maxWidth: 300 }}>
          {props.error() ?? ""}
        </Text>
      </If>
    </View>
  );
}
