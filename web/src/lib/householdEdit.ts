/**
 * The transaction editor's form, and the `confirmHouseholdEnrichment`
 * confirmation it turns into: a value changed is set as the person's own,
 * a value emptied is cleared, and one left alone isn't sent (the API marks
 * it confirmed, since the person saw it and saved).
 */

/** What the editor reads of a transaction. */
export interface EditableTxn {
  readonly id: string;
  readonly kind: string | null | undefined;
  readonly category: string | null | undefined;
  readonly merchantId: string | null | undefined;
  readonly beneficiaryPersonId: string | null | undefined;
  readonly eventId: string | null | undefined;
  readonly tags: readonly string[];
  readonly essential: boolean | null | undefined;
  readonly business: boolean | null | undefined;
  readonly spread:
    { readonly from: string; readonly to: string } | null | undefined;
}

/** Every value as a form holds it: `""` is "not set". */
export interface EditForm {
  kind: string;
  category: string;
  merchantId: string;
  beneficiaryPersonId: string;
  eventId: string;
  /** Comma- or space-separated. */
  tags: string;
  /** `""`, `"yes"` or `"no"`. */
  essential: string;
  business: string;
  spreadFrom: string;
  spreadTo: string;
}

export interface Confirmation {
  txnId: string;
  kind?: string;
  category?: string;
  merchantId?: string;
  beneficiaryPersonId?: string;
  eventId?: string;
  tags?: string[];
  essential?: boolean;
  business?: boolean;
  spread?: { from: string; to: string };
  clear: string[];
}

const yesNo = (v: boolean | null | undefined) =>
  v == null ? "" : v ? "yes" : "no";

/** The form for `t` as it stands. */
export function formOf(t: EditableTxn): EditForm {
  return {
    kind: t.kind ?? "",
    category: t.category ?? "",
    merchantId: t.merchantId ?? "",
    beneficiaryPersonId: t.beneficiaryPersonId ?? "",
    eventId: t.eventId ?? "",
    tags: t.tags.join(", "),
    essential: yesNo(t.essential),
    business: yesNo(t.business),
    spreadFrom: t.spread?.from ?? "",
    spreadTo: t.spread?.to ?? "",
  };
}

/** Tags as the API stores them: lowercased, de-duplicated. */
export function parseTags(text: string): string[] {
  return [
    ...new Set(
      text
        .split(/[,\s]+/)
        .map((s) => s.replace(/^#/, "").trim().toLowerCase())
        .filter(Boolean),
    ),
  ];
}

/**
 * The confirmation that makes `t` what `form` says, or a sentence saying
 * why it can't be sent.
 */
export function buildConfirmation(
  t: EditableTxn,
  form: EditForm,
): Confirmation | string {
  const c: Confirmation = { txnId: t.id, clear: [] };
  const ids: [
    keyof EditForm,
    string,
    keyof Confirmation,
    string | null | undefined,
  ][] = [
    ["kind", "KIND", "kind", t.kind],
    ["category", "CATEGORY", "category", t.category],
    ["merchantId", "MERCHANT", "merchantId", t.merchantId],
    [
      "beneficiaryPersonId",
      "BENEFICIARY",
      "beneficiaryPersonId",
      t.beneficiaryPersonId,
    ],
    ["eventId", "EVENT", "eventId", t.eventId],
  ];
  for (const [key, field, out, was] of ids) {
    const now = form[key];
    if (now === (was ?? "")) continue;
    if (now === "") c.clear.push(field);
    else (c as unknown as Record<string, unknown>)[out] = now;
  }
  for (const [key, field, was] of [
    ["essential", "ESSENTIAL", t.essential],
    ["business", "BUSINESS", t.business],
  ] as const) {
    const now = form[key];
    if (now === yesNo(was)) continue;
    if (now === "") c.clear.push(field);
    else c[key] = now === "yes";
  }
  const tags = parseTags(form.tags);
  const same =
    tags.length === t.tags.length &&
    [...tags].sort().join("\n") === [...t.tags].sort().join("\n");
  if (!same) {
    if (tags.length === 0) c.clear.push("TAGS");
    else if (tags.length > 10) return "A transaction takes at most 10 tags.";
    else c.tags = tags;
  }
  const from = form.spreadFrom;
  const to = form.spreadTo;
  if ((from === "") !== (to === "")) {
    return "A spread needs both its first and last day.";
  }
  if (from !== "" && from > to) {
    return "A spread's first day is after its last.";
  }
  if (from === "" && t.spread) c.clear.push("SPREAD");
  else if (from !== "" && (from !== t.spread?.from || to !== t.spread?.to)) {
    c.spread = { from, to };
  }
  return c;
}

/** Why a linked transaction's kind can't change, or `null`. */
export function pinnedKindNote(t: {
  readonly transferTxnId?: string | null;
  readonly refundOfTxnId?: string | null;
}): string | null {
  if (t.transferTxnId)
    return "Its kind is fixed by its transfer link; unlink it to change it.";
  if (t.refundOfTxnId)
    return "Its kind is fixed by its refund link; unlink it to change it.";
  return null;
}
