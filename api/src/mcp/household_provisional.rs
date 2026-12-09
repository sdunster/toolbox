//! MCP tools for provisional household transactions (see CLAUDE.md's
//! "Provisional transactions" entry): entering a purchase from its receipt
//! before the bank's export has it, and matching it to its bank transaction
//! once that arrives.
//!
//! Like every household tool these run one fixed GraphQL document as the
//! caller and **never send email**. A match is a proposal with a
//! confidence; undoing one, and voiding, record the user's decision.
//! Correcting a wrong figure on an open one (`update_…`) is the agent
//! fixing its own entry, so it needs no such word — which is why it exists:
//! a void is permanent.

use serde_json::{Value, json};

use crate::app::{App, HasDb, HasMail, HasQueue, HasStorage};

use super::finance::{rename, string_arg, wrap};
use super::household::{
    TXN_BRIEF_FIELDS, enrichment_props, txn_schema, verbose_prop, written_txn_fields,
};
use super::tool::{ToolContext, ToolOutcome, missing_argument};

fn match_result_schema() -> Value {
    let fields = json!({ "type": "array", "items": { "type": "string" } });
    json!({ "type": "object", "properties": {
        "transaction": txn_schema(),
        "provisional": txn_schema(),
        "changed": { "type": "boolean", "description": "false when there was nothing to do." },
        "taken": fields.clone(),
        "kept": fields,
        "splitsScaled": { "type": "boolean" },
        "splitsDropped": { "type": "boolean" },
        "receiptsMoved": { "type": "integer" },
    } })
}

pub fn catalogue() -> Vec<Value> {
    let mut enrichment = enrichment_props();
    enrichment.remove("txnId");
    vec![
        json!({
            "name": "create_household_provisional_transaction",
            "title": "Enter a purchase from its receipt",
            "description": "Enter a purchase in a HOUSEHOLD instance from its receipt (an \
                emailed receipt, a photo) BEFORE the bank's export has it: a PROVISIONAL \
                transaction. When you also have the receipt itself to attach, use \
                record_household_purchase instead: it does this, attaches the receipt and \
                records its lines in one call. It counts as spending straight away and takes everything an \
                imported transaction does - enrichment, a split, a spread, receipts \
                (attach_household_receipt, set_household_receipt_items) - and is later \
                matched to its bank transaction (match_household_provisional_transaction). \
                FIRST check the purchase isn't already imported: when imported transactions \
                of the same amount within a week exist, NOTHING is created and they come \
                back as `candidates` - attach the receipt to the right one instead, and \
                pass `createAnyway: true` only if none of them is this purchase. \
                `amountCents` is signed from the account's side: NEGATIVE for a purchase. \
                Give `accountId` when the receipt or the user says which card or account \
                paid; when nobody knows, leave it out and give `currency` - candidates are \
                then looked for in every account, and matching it later settles the \
                account. Don't guess one. Give `sourceRef` (the email's Message-ID, the receipt or order number) \
                whenever there is one: entering the same one again returns the first \
                (`alreadyExists`) instead of a duplicate. `enrichment` is recorded as an AI \
                proposal with your `confidence`. Any member. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "accountId": { "type": "string", "description": "The account it was paid \
                        from (list_household_accounts) - where its bank transaction will \
                        turn up. Optional: leave it out when it isn't known." },
                    "date": { "type": "string", "description": "YYYY-MM-DD, the day of the \
                        purchase." },
                    "amountCents": { "type": "integer", "description": "Signed: negative for \
                        a purchase, positive for money back." },
                    "currency": { "type": "string", "description": "ISO code of the amount \
                        AS THE RECEIPT PRINTS IT. If omitted it defaults to the ACCOUNT's \
                        currency, which is wrong for an AUD receipt paid on a USD card: \
                        pass it whenever the receipt's currency isn't certain to be the \
                        account's. Required without `accountId`. A wrong one can be fixed \
                        with update_household_provisional_transaction." },
                    "description": { "type": "string", "description": "What it was - usually \
                        the merchant as the receipt names it. At most 200 characters." },
                    "sourceRef": { "type": "string", "description": "What it was entered \
                        from (the email's Message-ID, an order number); at most 300 \
                        characters. It is an idempotency key: entering the same one again \
                        returns the first transaction (`alreadyExists`) instead of a \
                        duplicate, so a call that failed part-way can be repeated." },
                    "enrichment": { "type": "object", "properties": enrichment,
                        "description": "What it means, as in propose_household_enrichment." },
                    "confidence": { "type": "integer", "minimum": 0, "maximum": 100,
                        "description": "Required with `enrichment`." },
                    "createAnyway": { "type": "boolean", "default": false },
                    "verbose": verbose_prop(),
                },
                "required": ["instanceId", "date", "amountCents", "description"],
            },
            "outputSchema": wrap("result", json!({ "type": "object", "properties": {
                "transaction": { "type": ["object", "null"], "description": "null when \
                    nothing was created because of `candidates`." },
                "created": { "type": "boolean" },
                "alreadyExists": { "type": "boolean" },
                "candidates": { "type": "array", "items": { "type": "object" },
                    "description": "Imported transactions that could already be this \
                        purchase." },
            } })),
            "annotations": { "title": "Enter a purchase from its receipt",
                "idempotentHint": true },
        }),
        json!({
            "name": "list_household_provisional_transactions",
            "title": "List provisional transactions",
            "description": "The provisional transactions of a HOUSEHOLD instance still \
                waiting for their bank transaction, oldest first. Each has `candidates` - \
                imported transactions of the same amount within a week, closest first - \
                and `stale`: its account's imports (for one with no account, every \
                account's in its currency) have gone a week past it and it is still \
                unmatched, so its bank transaction is probably there under another \
                amount or date (and the purchase is being counted twice) or it never \
                reached the account. For each: match it \
                (match_household_provisional_transaction), fix a wrong figure \
                (update_household_provisional_transaction), or ask the user whether to \
                void it. Any member can read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "verbose": verbose_prop(),
                },
                "required": ["instanceId"],
            },
            "outputSchema": wrap("provisional", json!({ "type": "array", "items": {
                "type": "object", "properties": {
                    "transaction": { "type": "object" },
                    "stale": { "type": "boolean" },
                    "candidates": { "type": "array", "items": { "type": "object" } },
                } } })),
            "annotations": { "title": "List provisional transactions", "readOnlyHint": true,
                "idempotentHint": true },
        }),
        json!({
            "name": "match_household_provisional_transaction",
            "title": "Match a provisional transaction to its bank transaction",
            "description": "Say that a provisional transaction and an imported one are the \
                same purchase. The IMPORTED one stays - it is the bank's fact - and takes \
                the provisional one's enrichment, split, spread and receipts; the \
                provisional one is kept but leaves every listing and total, so the \
                purchase is counted once. The provisional one's values win over a rule's \
                or an earlier guess on the imported one, but never over a field the user \
                set or confirmed there (`kept`). The amounts must be equal in the same \
                currency; where they honestly differ (a tip, a card surcharge, a foreign \
                purchase) pass `allowAmountDifference: true` - the IMPORTED amount is the \
                one kept and a split is scaled to it (`splitsScaled`). Give an honest \
                `confidence` (0-100). It can be undone with \
                unmatch_household_provisional_transaction. Any member. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "provisionalTxnId": { "type": "string" },
                    "txnId": { "type": "string", "description": "The imported transaction." },
                    "confidence": { "type": "integer", "minimum": 0, "maximum": 100 },
                    "allowAmountDifference": { "type": "boolean", "default": false },
                    "verbose": verbose_prop(),
                },
                "required": ["instanceId", "provisionalTxnId", "txnId", "confidence"],
            },
            "outputSchema": wrap("result", match_result_schema()),
            "annotations": { "title": "Match a provisional transaction",
                "idempotentHint": true },
        }),
        json!({
            "name": "unmatch_household_provisional_transaction",
            "title": "Undo a provisional match",
            "description": "Record the USER'S decision that a provisional transaction and \
                the imported one it was matched to are NOT the same purchase - call it only \
                on the user's word. The imported transaction's enrichment goes back to what \
                it was before the match (anything set on it since goes with it), the \
                provisional one is open again with its own values, and the receipts that \
                came with it return to it. Any member. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "provisionalTxnId": { "type": "string" },
                    "verbose": verbose_prop(),
                },
                "required": ["instanceId", "provisionalTxnId"],
            },
            "outputSchema": wrap("result", match_result_schema()),
            "annotations": { "title": "Undo a provisional match", "idempotentHint": false },
        }),
        json!({
            "name": "update_household_provisional_transaction",
            "title": "Correct a provisional transaction",
            "description": "Correct a provisional transaction IN PLACE - a wrong currency, \
                amount, date, description or account - instead of voiding it and entering \
                it again (a void is permanent and keeps the sourceRef, so the purchase \
                couldn't be re-entered under it). Only what you pass changes; the currency \
                is never defaulted, so name it if it is the thing being fixed. Only an OPEN \
                provisional transaction can be edited: not an imported one, nor one already \
                matched or voided. Its meaning (category, merchant, ...), receipts and \
                sourceRef are untouched; a split is scaled pro rata to a new amount. An \
                exact AUD amount (set_household_aud_amounts) or a finance link that the \
                change would contradict is refused until the user has cleared it. The edit \
                is recorded in the transaction's history. This is correcting your own \
                entry, not a decision of the user's. Any member. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "txnId": { "type": "string", "description": "The provisional \
                        transaction." },
                    "accountId": { "type": "string", "description": "Move it to another \
                        account (list_household_accounts). It can't be taken off." },
                    "date": { "type": "string", "description": "YYYY-MM-DD." },
                    "amountCents": { "type": "integer", "description": "Signed: negative \
                        for a purchase." },
                    "currency": { "type": "string", "description": "ISO code of the amount \
                        as the receipt prints it." },
                    "description": { "type": "string", "description": "At most 200 \
                        characters." },
                    "verbose": verbose_prop(),
                },
                "required": ["instanceId", "txnId"],
            },
            "outputSchema": wrap("transaction", json!({ "type": "object" })),
            "annotations": { "title": "Correct a provisional transaction",
                "idempotentHint": true },
        }),
        json!({
            "name": "void_household_provisional_transaction",
            "title": "Void a provisional transaction",
            "description": "Record the USER'S decision to give up on a provisional \
                transaction - entered by mistake, a duplicate, or a purchase that never \
                reached the account. Call it only on the user's word. It is kept, with its \
                receipts, but leaves every listing and total. THERE IS NO UN-VOID. If its \
                bank transaction exists, match it instead. Any member. Sends no email.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "instanceId": { "type": "string" },
                    "txnId": { "type": "string" },
                    "reason": { "type": "string", "description": "Why, in a few words (at \
                        most 200 characters)." },
                    "verbose": verbose_prop(),
                },
                "required": ["instanceId", "txnId"],
            },
            "outputSchema": wrap("transaction", json!({ "type": "object" })),
            "annotations": { "title": "Void a provisional transaction",
                "destructiveHint": true, "idempotentHint": true },
        }),
    ]
}

pub async fn dispatch<A>(
    ctx: &ToolContext<'_, A>,
    name: &str,
    arguments: &Value,
) -> Option<ToolOutcome>
where
    A: App + HasDb + HasMail + HasStorage + HasQueue + Send + Sync + 'static,
{
    if !matches!(
        name,
        "create_household_provisional_transaction"
            | "list_household_provisional_transactions"
            | "match_household_provisional_transaction"
            | "unmatch_household_provisional_transaction"
            | "void_household_provisional_transaction"
            | "update_household_provisional_transaction"
    ) {
        return None;
    }
    let Some(instance_id) = string_arg(arguments, "instanceId") else {
        return Some(missing_argument("instanceId"));
    };
    macro_rules! need {
        ($name:literal) => {
            match string_arg(arguments, $name) {
                Some(v) => v,
                None => return Some(missing_argument($name)),
            }
        };
    }
    let flag = |name: &str| {
        arguments
            .get(name)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    let txn = written_txn_fields(arguments);
    let brief = if flag("verbose") {
        txn
    } else {
        TXN_BRIEF_FIELDS
    };
    let match_fields = format!(
        "changed taken kept splitsScaled splitsDropped receiptsMoved \
         transaction {{ {txn} }} provisional {{ {txn} }}"
    );
    Some(match name {
        "create_household_provisional_transaction" => {
            let Some(amount) = arguments.get("amountCents").and_then(Value::as_i64) else {
                return Some(missing_argument("amountCents"));
            };
            let doc = format!(
                "mutation McpCreateProvisional($instanceId: ID!, \
                 $input: HouseholdProvisionalInput!, $enrichment: HouseholdEnrichmentInput, \
                 $confidence: Int, $anyway: Boolean!) {{ \
                 createHouseholdProvisionalTransaction(instanceId: $instanceId, input: $input, \
                 enrichment: $enrichment, confidence: $confidence, createAnyway: $anyway) \
                 {{ created alreadyExists transaction {{ {txn} }} candidates {{ {brief} }} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "input": {
                    "accountId": string_arg(arguments, "accountId"),
                    "date": need!("date"),
                    "amountCents": amount,
                    "currency": string_arg(arguments, "currency"),
                    "description": need!("description"),
                    "sourceRef": string_arg(arguments, "sourceRef"),
                },
                "enrichment": arguments.get("enrichment").filter(|v| v.is_object()),
                "confidence": arguments.get("confidence").and_then(Value::as_i64),
                "anyway": flag("createAnyway"),
            });
            rename(
                ctx.run(&doc, vars).await,
                "createHouseholdProvisionalTransaction",
                "result",
            )
        }
        "list_household_provisional_transactions" => {
            let doc = format!(
                "query McpProvisional($instanceId: ID!) {{ \
                 householdProvisionalTransactions(instanceId: $instanceId) {{ stale \
                 transaction {{ {brief} sourceRef kind category }} candidates {{ {brief} }} }} }}"
            );
            rename(
                ctx.run(&doc, json!({ "instanceId": instance_id })).await,
                "householdProvisionalTransactions",
                "provisional",
            )
        }
        "match_household_provisional_transaction" => {
            let Some(confidence) = arguments.get("confidence").and_then(Value::as_i64) else {
                return Some(missing_argument("confidence"));
            };
            let doc = format!(
                "mutation McpMatchProvisional($instanceId: ID!, $provisionalTxnId: ID!, \
                 $txnId: ID!, $confidence: Int!, $allow: Boolean!) {{ \
                 matchHouseholdProvisionalTransaction(instanceId: $instanceId, \
                 provisionalTxnId: $provisionalTxnId, txnId: $txnId, confidence: $confidence, \
                 allowAmountDifference: $allow) {{ {match_fields} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "provisionalTxnId": need!("provisionalTxnId"),
                "txnId": need!("txnId"),
                "confidence": confidence,
                "allow": flag("allowAmountDifference"),
            });
            rename(
                ctx.run(&doc, vars).await,
                "matchHouseholdProvisionalTransaction",
                "result",
            )
        }
        "unmatch_household_provisional_transaction" => {
            let doc = format!(
                "mutation McpUnmatchProvisional($instanceId: ID!, $provisionalTxnId: ID!) {{ \
                 unmatchHouseholdProvisionalTransaction(instanceId: $instanceId, \
                 provisionalTxnId: $provisionalTxnId) {{ {match_fields} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "provisionalTxnId": need!("provisionalTxnId"),
            });
            rename(
                ctx.run(&doc, vars).await,
                "unmatchHouseholdProvisionalTransaction",
                "result",
            )
        }
        "update_household_provisional_transaction" => {
            let doc = format!(
                "mutation McpUpdateProvisional($instanceId: ID!, $txnId: ID!, \
                 $input: HouseholdProvisionalUpdateInput!) {{ \
                 updateHouseholdProvisionalTransaction(instanceId: $instanceId, txnId: $txnId, \
                 input: $input) {{ {brief} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "txnId": need!("txnId"),
                "input": {
                    "accountId": string_arg(arguments, "accountId"),
                    "date": string_arg(arguments, "date"),
                    "amountCents": arguments.get("amountCents").and_then(Value::as_i64),
                    "currency": string_arg(arguments, "currency"),
                    "description": string_arg(arguments, "description"),
                },
            });
            rename(
                ctx.run(&doc, vars).await,
                "updateHouseholdProvisionalTransaction",
                "transaction",
            )
        }
        "void_household_provisional_transaction" => {
            let doc = format!(
                "mutation McpVoidProvisional($instanceId: ID!, $txnId: ID!, $reason: String) {{ \
                 voidHouseholdProvisionalTransaction(instanceId: $instanceId, txnId: $txnId, \
                 reason: $reason) {{ {txn} }} }}"
            );
            let vars = json!({
                "instanceId": instance_id,
                "txnId": need!("txnId"),
                "reason": string_arg(arguments, "reason"),
            });
            rename(
                ctx.run(&doc, vars).await,
                "voidHouseholdProvisionalTransaction",
                "transaction",
            )
        }
        _ => return None,
    })
}
