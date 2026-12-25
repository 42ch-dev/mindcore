// The creation form: one column with 名称, 标签, 简介 and 别名 / 关键词, and one primary action.
// It creates a Mind, or finishes one whose definition did not save, and nothing else.
import { Text, View } from "nsh";
import { Input } from "nsh/base";
import type { InputRef, ViewProps } from "nsh";
import type { DefinitionDraft } from "../state/minds";
import { NAME_REQUIRED } from "../state/minds";
import { focusRing, headingStyle, tokens, useNarrowWindow, useStackedLayout } from "./Window";

const labelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 400,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

function inputStyle(multiline: boolean) {
  return {
    fontFamily: tokens.sans,
    fontSize: 13,
    lineHeight: 20.8,
    color: tokens.ink,
    backgroundColor: tokens.paper,
    borderWidth: 1,
    borderColor: tokens.control,
    borderRadius: 8,
    paddingHorizontal: 12,
    paddingVertical: 8,
    minHeight: multiline ? 64 : 36,
    placeholderColor: tokens.inkLabel,
    caretColor: tokens.accent,
  } as const;
}

function Field(props: { label: string; children: ViewProps["children"] }) {
  return (
    <View style={{ gap: 6 }}>
      <Text style={labelStyle}>{props.label}</Text>
      {props.children}
    </View>
  );
}

export function Creation(props: {
  title: string;
  lead?: string;
  notice?: string;
  draft: DefinitionDraft;
  nameMissing: boolean;
  failure: string | null;
  submitLabel: string;
  submitting: boolean;
  readOnly?: boolean;
  onDraft: (field: keyof DefinitionDraft, value: string) => void;
  onSubmit: () => void;
  onCancel?: () => void;
  nameRef: (node: InputRef | null) => void;
}) {
  const narrow = useNarrowWindow();
  const stacked = useStackedLayout();
  return (
    <View disabled={props.submitting} style={{ width: "100%", maxWidth: 560, gap: 20 }}>
      <Text style={headingStyle(narrow())}>{props.title}</Text>
      <If when={props.lead}>
        {(lead) => (
          <Text style={{ fontFamily: tokens.sans, fontSize: 13, lineHeight: 20.8, color: tokens.inkSecondary }}>
            {lead()}
          </Text>
        )}
      </If>
      <If when={props.notice}>
        {(notice) => (
          <Text style={{ fontFamily: tokens.sans, fontSize: 13, lineHeight: 20.8, color: tokens.inkSecondary }}>
            {notice()}
          </Text>
        )}
      </If>
      <Field label="名称">
        <Input
          ref={props.nameRef}
          testID="name"
          accessibilityLabel="名称"
          value={props.draft.name}
          onChange={(event) => props.onDraft("name", event.value)}
          onSubmit={props.onSubmit}
          submitBehavior="submit"
          autoCapitalize="none"
          readonly={props.submitting}
          accessibilityState={{ invalid: props.nameMissing }}
          accessibilityDescription={props.nameMissing ? NAME_REQUIRED : undefined}
          focusVisibleStyle={focusRing}
          style={inputStyle(false)}
        />
        <If when={props.nameMissing}>
          <Text
            testID="name-error"
            style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.inkSecondary }}
          >
            {NAME_REQUIRED}
          </Text>
        </If>
      </Field>
      <Field label="标签">
        <Input
          testID="tags"
          accessibilityLabel="标签"
          value={props.draft.tags}
          onChange={(event) => props.onDraft("tags", event.value)}
          onSubmit={props.onSubmit}
          submitBehavior="submit"
          autoCapitalize="none"
          readonly={props.submitting}
          focusVisibleStyle={focusRing}
          style={inputStyle(false)}
        />
      </Field>
      <Field label="简介">
        <Input
          testID="description"
          accessibilityLabel="简介"
          value={props.draft.description}
          onChange={(event) => props.onDraft("description", event.value)}
          multiline
          readonly={props.submitting}
          focusVisibleStyle={focusRing}
          style={inputStyle(true)}
        />
      </Field>
      <Field label="别名 / 关键词">
        <Input
          testID="aliases"
          accessibilityLabel="别名 / 关键词"
          value={props.draft.aliases}
          onChange={(event) => props.onDraft("aliases", event.value)}
          onSubmit={props.onSubmit}
          submitBehavior="submit"
          autoCapitalize="none"
          readonly={props.submitting}
          focusVisibleStyle={focusRing}
          style={inputStyle(false)}
        />
      </Field>
      <If when={props.failure}>
        {(failure) => (
          <Text
            testID="form-failure"
            style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.inkSecondary }}
          >
            {failure()}
          </Text>
        )}
      </If>
      <View
        style={{
          flexDirection: stacked() ? "column" : "row",
          justifyContent: "flex-end",
          alignItems: "stretch",
          gap: 8,
        }}
      >
        <If when={props.onCancel}>
          <View
            testID="cancel-create"
            role="button"
            onPress={() => props.onCancel?.()}
            hoverStyle={{ backgroundColor: tokens.panel }}
            focusVisibleStyle={focusRing}
            style={{
              minHeight: 34,
              paddingHorizontal: 15,
              borderRadius: 8,
              borderWidth: 1,
              borderColor: tokens.control,
              backgroundColor: tokens.paper,
              alignItems: "center",
              justifyContent: "center",
            }}
          >
            <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 500, color: tokens.ink }}>取消</Text>
          </View>
        </If>
        <View
          testID="create-submit"
          role="button"
          disabled={props.submitting || !!props.readOnly}
          accessibilityState={{ disabled: props.submitting || !!props.readOnly }}
          onPress={props.onSubmit}
          hoverStyle={props.readOnly ? undefined : { backgroundColor: tokens.accentPressed }}
          activeStyle={props.readOnly ? undefined : { backgroundColor: tokens.accentActive }}
          focusVisibleStyle={focusRing}
          style={{
            minHeight: 34,
            paddingHorizontal: 15,
            borderRadius: 8,
            backgroundColor: props.readOnly ? tokens.paper : tokens.accent,
            borderWidth: props.readOnly ? 1 : 0,
            borderColor: tokens.control,
            opacity: props.readOnly ? 0.5 : 1,
            alignItems: "center",
            justifyContent: "center",
          }}
        >
          <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 500, color: props.readOnly ? tokens.ink : "#ffffff" }}>
            {props.submitting ? "保存中…" : props.submitLabel}
          </Text>
        </View>
      </View>
    </View>
  );
}
