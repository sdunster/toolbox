# Database Schema Reference

Toolbox uses DynamoDB as its database backend. All tables are defined in `infra/dynamodb.tf` —
that file, not this one, is the source of truth for the deployed tables; `api/src/bin/local-tables.rs`
is transcribed from it by hand for local development and must be kept in sync (`make
local-tables-check` in CI is the tripwire). This project is prod-only, so unlike some sibling
projects there is no parallel test-prefix table set: every table here is named
`{DB_PREFIX}_{entity}`, and `DB_PREFIX` is `prod` in the deployed stack, `local` in local
development.

All tables use `PAY_PER_REQUEST` billing (on-demand capacity); there is no provisioned throughput
to tune. Hash keys are a 12-char nanoid unless noted otherwise (a few tables — `inbound_address`,
`login_code`, `email_suppression`, `processed_message` — key on a natural value instead, called out
below).

DynamoDB only enforces uniqueness on the primary key. All other uniqueness requirements (e.g. one
`slug` per instance) are enforced at the application layer.

In DynamoDB, only attributes that are part of a table key or a GSI key must be declared in the
table definition. All other fields are schema-free per item — they exist because application code
writes them, not because DynamoDB requires them.

All IDs are exposed to the API layer as opaque strings. Conversion/validation happens inside
`dynamodb.rs`, never in callers.

**House rule (see `CLAUDE.md`): optional attributes are omitted, never written as `Null`.**
Clearing an optional value means removing the attribute (`REMOVE` in an update expression), not
setting it to null — this matters most for the sparse-GSI marker attributes below, where an
absent attribute is what drops a row out of an index.

---

## Schema

### `{prefix}_instance`

| Attribute | Type | Role                   |
| --------- | ---- | ---------------------- |
| `id`      | S    | Hash key (PK) — nanoid |
| `slug`    | S    | GSI hash key           |

**GSIs:**

| GSI          | Hash key | Sort key | Projection | Purpose                                                              |
| ------------ | -------- | -------- | ---------- | -------------------------------------------------------------------- |
| `slug-index` | `slug`   | —        | KEYS_ONLY  | Resolve a URL slug (`/app/:slug`, `/submit/:slug`) to an instance id |

`KEYS_ONLY` is deliberately minimal: the resolved id drives a separate `GetItem` for the full
instance record, so projecting more into the index would just be wasted storage.

**Non-obvious attributes (not in the table definition):**

- `name` (S) — display name
- `kind` (S) — `"finance"` or `"household"`; absent means `"support"`. Set once at creation
  (`createInstance`/`instance create --kind`), **immutable after creation** — no mutation and no
  CLI command changes it. See CLAUDE.md's "Finance" house rule for the kind-isolation rule this
  drives (a support-only operation rejects a finance instance identically to a missing/deleted
  one; a finance-only operation rejects a support instance with a plain validation error).
- `from_name` (S) — the `From:` display name used on outbound mail
- `signature` (S) — appended to outbound replies
- `public_submission_enabled` (Bool) — opt-in, default off/absent; gates whether the instance
  appears in the bare `/submit` list. Support instances only in practice — `publicInstances`/
  `requestSubmitCode` both also require `kind = support`.
- `business_name`, `business_abn`, `business_address`, `business_phone`, `business_email`,
  `payment_details` (all S) — finance settings: the seller details and payment footer an invoice
  prints. Finance instances only (nothing enforces that at the storage layer; every write path
  that could set them, `updateFinanceSettings`, rejects a support instance first). Full-replace
  write: every call to `updateFinanceSettings` writes every field, and a blank string `REMOVE`s
  the attribute rather than storing an empty one.
- `gst_registered` (Bool) — finance setting, only ever written `true`; absent means not
  registered for GST, same omit convention as `deleted` below.
- `currency` (S) — finance setting; absent means `"AUD"` (`db::Instance::currency_or_default`).
  A non-blank value must be 3 uppercase ASCII letters (`db::validate_currency_code`).
- `payment_terms_days` (N) — finance setting, `0..=365`; absent means 14
  (`db::DEFAULT_PAYMENT_TERMS_DAYS`). A client's own `payment_terms_days` overrides it.
- `invoice_number_prefix`, `credit_note_number_prefix` (S), `number_padding` (N) — finance
  instances only: how document numbers print (`db::NumberFormat`). Each is absent at its default —
  no invoice prefix, `CN-`, 3 digits. A prefix is at most 12 characters of letters, digits, space,
  `.`, `_` and `-`; padding is `1..=8`. Written by `setNumberFormat` (owner-or-superuser). Only the
  display changes — numbers stay integers — and each invoice's and credit note's
  `display_number` is frozen when it's issued, so a format change never relabels one.
- `broadcast_senders` (S) — support instances only: JSON list of saved broadcast senders
  (`db::BroadcastSender` — `{id, name, address}`), at most 20, absent when empty. Written whole by
  `set_broadcast_senders`, conditioned on the stored string still being the one the caller read
  (or absent), so concurrent edits fail with `CONFLICT` instead of losing one.
- `brands` (S) — finance instances only: JSON list of the instance's extra brands (`db::Brand` —
  `{id, name, email?, phone?, address?, payment_details?, archived?}`, `archived` only ever `true`),
  at most `db::MAX_BRANDS` (20), absent when empty. The finance settings above are the default
  brand and are not in it. Written whole by `set_brands`, conditioned exactly like
  `broadcast_senders`. See CLAUDE.md's "Brands" entry.
- `household_events` (S) — household instances only: JSON list of the one-offs a transaction
  can belong to (`db::HouseholdEvent` — `id`, `name`, optional `description`, `archived` only
  ever `true`, `created_at`, `updated_at`), absent when empty. A transaction's enrichment holds
  an event's `id` (`event_id`); names are unique ignoring case. Written whole by
  `set_household_events`, conditioned exactly like `brands`.
- `deleted` (Bool) — soft-delete marker, same omit convention: only ever
  written `true`; absent means active. Set/cleared only via
  `InstanceUpdateShape::SetDeleted` (`setInstanceDeleted`/`bin/cli.rs`'s
  `instance update --deleted`). A deleted instance is hidden from every
  ordinary path a member or requester reaches it through:
  - `User.memberships` filters it out — a former member's instance switcher
    stops showing it.
  - `Query.instance(slug)` resolves to `null` for it, identically to a slug
    that doesn't exist or one the caller isn't a member of (no probing).
  - Inbound mail addressed to it is dropped the same way mail to no known
    instance is (logged, no ticket opened, no mail sent) — see
    `inbound::pipeline::process_raw_message`'s step 4.
    `adminInstances`/`adminInstance` (superuser-only) deliberately do **not**
    filter it — restoring a deleted instance is what those queries are for.
    See "Known issues and risks" below for what this does _not_ close: a
    former member with a ticket id already in hand.

---

### `{prefix}_inbound_address`

| Attribute     | Type | Role                                                           |
| ------------- | ---- | -------------------------------------------------------------- |
| `address`     | S    | Hash key (PK) — lowercased full address or `*@domain` wildcard |
| `instance_id` | S    | GSI hash key                                                   |

The hash key is a natural value, not an opaque id: inbound-mail routing does a direct `GetItem`
on the lowercased, `+tag`-stripped recipient address, then falls back to `*@domain`. Making the
address itself the key means routing is a `GetItem`, not a `Query`.

**GSIs:**

| GSI                 | Hash key      | Sort key | Projection | Purpose                                                         |
| ------------------- | ------------- | -------- | ---------- | --------------------------------------------------------------- |
| `instance_id-index` | `instance_id` | —        | ALL        | Instance settings page: list every address owned by an instance |

`ALL`: the settings UI renders `address`/`kind`/`created_at` directly from the list, and an
instance has at most a handful of addresses, so the per-item storage cost of projecting
everything is negligible next to avoiding an N-way `BatchGetItem`.

**Non-obvious attributes:**

- `kind` (S) — e.g. `exact` or `wildcard`
- `created_at` (N) — Unix timestamp

---

### `{prefix}_user`

| Attribute | Type | Role                   |
| --------- | ---- | ---------------------- |
| `id`      | S    | Hash key (PK) — nanoid |
| `email`   | S    | GSI hash key           |

**GSIs:**

| GSI           | Hash key | Sort key | Projection | Purpose                                                                        |
| ------------- | -------- | -------- | ---------- | ------------------------------------------------------------------------------ |
| `email-index` | `email`  | —        | KEYS_ONLY  | Email-code login (`requestAuthCode`/`verifyAuthCode`): resolve email → user id |

`KEYS_ONLY` for the same reason as `instance.slug-index` — the login path only needs the id to
drive the next `GetItem`.

**Invariant: `email` is always trimmed and lowercase.** Every entry point that writes or looks up
a user email (`createUser`/`updateUser`, `requestAuthCode`/`verifyAuthCode`, the CLI's `user create`
and `--user`, dev auth) runs it through `db::normalize_user_email` first, so `Bob@Example.com` and
`bob@example.com` are the same user and collide on the taken-email pre-check. `email-index` itself
matches exactly — `get_user_id_by_email` must be given a normalized address. No migration shipped
with this: no stored email contained uppercase when it was introduced.

**Non-obvious attributes:**

- `name` (S)
- `enabled` (Bool)
- `created_at` (N) — Unix timestamp
- `access_time` (N) — Unix timestamp of the user's last authenticated request;
  absent until their first one. Throttled to at most one write per minute (see
  `auth::fetch_update_user_auth_info`), so it does not track requests precisely.
- `superuser` (Bool) — admin access to every instance's settings/membership/
  inbound addresses (the `Superuser`/`InstanceOwnerOrSuperuser` GraphQL
  guards) and **nothing else**: a superuser does not pass `Member`/
  `InstanceOwner` and has no implicit ticket access — see `CLAUDE.md`'s
  superuser boundary house rule. Same omit-optional-attributes convention as
  `instance.deleted`: only ever written `true`; absent means `false`.
  Grantable only via `bin/cli.rs`'s `user set-superuser` — no GraphQL
  mutation can set it.

---

### `{prefix}_membership`

| Attribute     | Type | Role                   |
| ------------- | ---- | ---------------------- |
| `id`          | S    | Hash key (PK) — nanoid |
| `instance_id` | S    | GSI hash key           |
| `user_id`     | S    | GSI hash key           |

**GSIs:**

| GSI                 | Hash key      | Sort key | Projection | Purpose                                                               |
| ------------------- | ------------- | -------- | ---------- | --------------------------------------------------------------------- |
| `instance_id-index` | `instance_id` | —        | ALL        | Instance settings page: list every member (and role) of an instance   |
| `user_id-index`     | `user_id`     | —        | ALL        | `me` query / instance switcher: list every instance a user belongs to |

`ALL` on both: a user typically belongs to a handful of instances, and an instance to a handful
of members, so rendering either list directly from the GSI beats an N-way `BatchGetItem`.

**Non-obvious attributes:**

- `role` (S) — `owner` \| `agent`
- `notify_new_ticket`, `notify_assigned_to_me`, `notify_assigned_to_me_updated`,
  `notify_unassigned_updated`, `notify_assigned_to_others_updated` (all Bool, all optional) — this
  member's `api/src/staff_notify.rs` email-notification preferences. Per the omit-optional-attributes
  house rule, an absent attribute means "use the default" (see `db::NotificationSettings`'s doc
  comment for what each defaults to), never `Bool(false)`; `updateNotificationSettings` `SET`s an
  attribute explicitly on either `true` or `false` and never `REMOVE`s one back to its default.
  Removing and re-adding a membership drops the row — and every attribute on it — so a re-added
  member starts back at the defaults.

---

### `{prefix}_ticket`

| Attribute           | Type | Role                                                                                                           |
| ------------------- | ---- | -------------------------------------------------------------------------------------------------------------- |
| `id`                | S    | Hash key (PK) — nanoid                                                                                         |
| `instance_status`   | S    | GSI hash key — `"{instance_id}#open"` \| `"{instance_id}#closed"` \| `"{instance_id}#deleted"`, always present |
| `instance_visible`  | S    | Sparse GSI hash key — `"{instance_id}"`, present only when status != `deleted`                                 |
| `instance_assignee` | S    | Sparse GSI hash key — `"{instance_id}#{assignee_user_id}"`, present only when assigned and visible             |
| `last_activity_at`  | N    | GSI sort key (all three listing GSIs)                                                                          |
| `instance_number`   | S    | GSI hash key — `"{instance_id}#{number}"`, always present                                                      |

**GSIs:**

| GSI                                        | Hash key            | Sort key           | Projection | Purpose                                                                     |
| ------------------------------------------ | ------------------- | ------------------ | ---------- | --------------------------------------------------------------------------- |
| `instance_status-last_activity_at-index`   | `instance_status`   | `last_activity_at` | ALL        | Open and Closed list pages, newest activity first                           |
| `instance_visible-last_activity_at-index`  | `instance_visible`  | `last_activity_at` | ALL        | All list page (every non-deleted ticket)                                    |
| `instance_assignee-last_activity_at-index` | `instance_assignee` | `last_activity_at` | ALL        | "Assigned to me" filter                                                     |
| `instance_number-index`                    | `instance_number`   | —                  | KEYS_ONLY  | Subject-tag resolution (`[#{slug}-{number}]`) during inbound-mail threading |

**The three composite marker attributes — `instance_status`, `instance_visible`,
`instance_assignee` — are the whole listing story**, and per the house rule (omit, never
`Null`) are written and `REMOVE`d, never nulled. DynamoDB only indexes an item into a GSI when
the GSI's hash-key attribute is _present_ on that item; writing an explicit `Null` would leave the
item indexed (with a null sort position) rather than dropping it out. Deleting a ticket removes
`instance_visible` and `instance_assignee` and flips `instance_status` to `…#deleted` — one write
drops the ticket out of every normal list while it stays queryable by id and by an explicit
`status: DELETED` filter.

`ALL` projection on the three listing GSIs: every ticket list page in the web UI renders
subject/status/requester/assignee/`last_activity_at` straight from the list response, so
projecting everything avoids a per-row `GetItem` for what is, by construction, the common case
(paging through a queue). `KEYS_ONLY` on `instance_number-index`: it is a single exact-match
lookup during inbound routing, and the caller does a follow-up strongly-consistent `GetItem`
before mutating the ticket anyway (GSI reads are only eventually consistent), so nothing is
gained by projecting more.

**Search (`searchTickets`, `ticket_search.rs`) has no index.** It reads the instance's tickets through
the listing GSIs above, newest activity first, and matches number, subject and requester/CC
addresses in memory: complete up to 5,000 tickets, and beyond that it reports that older ones weren't
searched. Message text isn't searched.

**Non-obvious attributes:**

- `instance_id` (S)
- `number` (N) — per-instance sequential ticket number; the human-visible part of
  `instance_number` and of the `[#{slug}-{number}]` subject tag
- `subject` (S)
- `status` (S) — `open` \| `closed` \| `deleted`; the un-composited form of `instance_status`'s
  suffix, kept alongside it because resolvers read `status` directly far more often than they
  need the composite
- `requester_emails` (SS) — string set
- `cc_emails` (SS) — string set
- `assignee_user_id` (S) — absent when unassigned
- `reply_token` (S) — opaque 16-char token embedded in `Reply-To` as `+t{reply_token}` for
  threading
- `created_at` (N)
- `updated_at` (N)

---

### `{prefix}_ticket_message`

| Attribute        | Type | Role                   |
| ---------------- | ---- | ---------------------- |
| `id`             | S    | Hash key (PK) — nanoid |
| `ticket_id`      | S    | GSI hash key           |
| `created_at`     | N    | GSI sort key           |
| `rfc_message_id` | S    | GSI hash key           |

**GSIs:**

| GSI                          | Hash key         | Sort key     | Projection | Purpose                                                                                           |
| ---------------------------- | ---------------- | ------------ | ---------- | ------------------------------------------------------------------------------------------------- |
| `ticket_id-created_at-index` | `ticket_id`      | `created_at` | ALL        | Thread view: every message for a ticket, in order                                                 |
| `rfc_message_id-index`       | `rfc_message_id` | —            | KEYS_ONLY  | Inbound-mail threading: resolve `In-Reply-To`/`References` to the message (and ticket) it answers |

`ALL` on `ticket_id-created_at-index`: the thread view renders `body_text`/`body_html`/
`attachments` directly from the list, and a ticket's message count is small enough that
projecting everything beats an N-way `GetItem` per page render. `KEYS_ONLY` on
`rfc_message_id-index`: this is an id-resolution step during inbound routing; the caller reads
the resolved message (and its parent ticket) with a separate strongly-consistent `GetItem` before
appending anything.

**Non-obvious attributes:**

- `kind` (S) — `inbound` \| `reply` \| `note` \| `system`. `note` rows are internal-only and
  filtered out of any requester-visible resolver — they are never emailed
- `author_user_id` (S) — present for `reply`/`note`; absent for `inbound`
- `from_email` (S) — present for `inbound`; absent otherwise
- `to_emails` / `cc_emails` (SS) — snapshot of the envelope at send/receive time, independent of
  the ticket's current requester/CC lists (which can change afterward)
- `body_text` (S), `body_html` (S) — absent if the message had no such part
- `in_reply_to` (S), `references` (S) — absent for the first message on a ticket
- `attachments` (list of `{s3_key, filename, content_type, size}`) — absent when empty
- `raw_s3_key` (S) — present only on `inbound` rows, pointing at the raw MIME in S3

---

### `{prefix}_counter`

| Attribute | Type | Role                                          |
| --------- | ---- | --------------------------------------------- |
| `id`      | S    | Hash key (PK) — the instance id, not a nanoid |

No GSIs. One counter row per instance; the row's `id` is the owning instance's id directly (not a
separately generated nanoid), since the counter's whole purpose is a 1:1 relationship with an
instance and there is no other access pattern to support.

The table also holds one **invoice-number reservation row** per finalized invoice:
`id = {instance_id}#invoice#{number}` (`db::invoice_number_reservation_id`; an instance id is a
nanoid, which never contains `#`, so it can't collide with a counter row), with `invoice_id` (S)
and `created_at` (N). It is created by the same `TransactWriteItems` that finalizes the invoice,
conditioned on `attribute_not_exists(id)` — the guarantee that no two invoices in an instance share
a number, now that `finalizeInvoice(number:)` can take one below the counter. Never removed, like
the finalized invoice it records. Every finalized invoice has one, and
`db::Handler::invoice_number_used` reads only it.

**Non-obvious attributes:**

- `next_ticket_number` (N) — incremented with an atomic `UpdateItem ADD`, never read-then-written;
  see "Known issues and risks" below for what happens if that rule is broken
- `last_invoice_number` (N) — the finance counterpart: the last invoice number handed out (so
  the next is this + 1). Same atomic-`ADD`-only rule, incremented by `finalizeInvoice`
  (`db::Handler::increment_invoice_counter`) and settable forward-only via `setNextInvoiceNumber`
  (`db::Handler::set_last_invoice_number`, condition
  `attribute_not_exists(last_invoice_number) OR last_invoice_number <= :new_value`). An owner's
  `finalizeInvoice(number:)` (importing an existing invoice under its original number) doesn't
  `ADD`: it moves the counter up to that number through the same forward-only write — a no-op
  for a number at or below it — so automatic numbering continues after the highest number used
  and never lands on a claimed one. Absent means `0` — `FinanceSettingsInfo.nextInvoiceNumber`
  reads this lazily (a single `GetItem`, not carried on every `Instance` fetch) and reports
  `this + 1`. See "Known issues and risks" for the same gap-not-duplicate reasoning as
  `next_ticket_number`.
- `last_credit_note_number` (N) — the credit-note sequence, under exactly the same rules:
  incremented by `issueCreditNote` (`db::Handler::increment_credit_note_counter`) before its
  transaction, so a failed issue leaves a gap, never a duplicate; moved forward by
  `setNextCreditNoteNumber` or an owner's `issueCreditNote(input: { number })`.

The table also holds one **credit-note number reservation row** per credit note,
`id = {instance_id}#credit_note#{number}` (`db::credit_note_number_reservation_id`), with
`credit_note_id` (S) and `created_at` (N), created by the credit note's issuing transaction
conditioned on `attribute_not_exists(id)` — the same guarantee, and the same shape, as the
invoice reservation rows above.

---

### `{prefix}_login_code`

| Attribute | Type | Role                               |
| --------- | ---- | ---------------------------------- |
| `email`   | S    | Hash key (PK) — the address itself |

No GSIs. Ephemeral: `ttl { attribute_name = "expires_at" }`, no deletion protection, no PITR — a
login code is worthless once expired, so there is nothing to protect.

**Exclusively backs `requestAuthCode`/`verifyAuthCode` (authenticated user login).** The public
submit form's email-verification code is a structurally different table (`ephemeral_state`, `kind:
"submit_code"`) — see that table's entry above for why the separation is load-bearing.

**`email` (the hash key) is always trimmed and lowercase**, same invariant and same
`db::normalize_user_email` normalizer as `user.email` above — `requestAuthCode`/`verifyAuthCode`
normalize the `email` argument once, up front, and use that normalized value for every read/write
on this table, so a login code requested as `Bob@Example.com` is found again by
`bob@example.com`.

**Non-obvious attributes:**

- `code_hash` (S) — sha256 of the 6-digit code, never the code itself
- `expires_at` (N) — 10 minutes from issuance; drives DynamoDB TTL deletion
- `attempts` (N) — incremented per failed `verifyAuthCode`; burned after 5
- `last_sent_at` (N) — enforces the one-send-per-30s rate limit

---

### `{prefix}_user_token`

| Attribute | Type | Role                   |
| --------- | ---- | ---------------------- |
| `id`      | S    | Hash key (PK) — nanoid |

**No GSIs.** The token string carries its own row id (`mtu_{id}.{secret}`), so verification
(`auth::verify_token`'s `mtu_` branch) is a strongly consistent `GetItem` on `id` followed by a
constant-time comparison of the full presented token's sha256 against the stored `token_hash` —
the same shape as `api_token` below, so a just-issued session authenticates on its very first
request with no GSI eventual-consistency window.

**Non-obvious attributes:**

- `user_id` (S)
- `token_hash` (S) — sha256 of the full `mtu_{id}.{secret}` token; the token itself is never stored
- `expires_at` (N) — 72 hours from issuance, pushed forward to 72 hours from now on each use
  (throttled to once a minute). Not the table's TTL attribute — `user_token` is a
  durable table with deletion protection + PITR, not one of the three ephemeral tables, so expiry
  is enforced by application-layer comparison against `expires_at`, not by DynamoDB TTL

---

### `{prefix}_oauth_grant`

One row per OAuth client a user has authorized for the MCP interface (`oauth.rs`). A grant is the
unit of revocation: rotating the access or refresh token rewrites the same row.

| Attribute | Type | Role                   |
| --------- | ---- | ---------------------- |
| `id`      | S    | Hash key (PK) — nanoid |
| `user_id` | S    | GSI hash key           |

**GSIs:**

| GSI             | Hash key  | Sort key | Projection | Purpose                        |
| --------------- | --------- | -------- | ---------- | ------------------------------ |
| `user_id-index` | `user_id` | —        | ALL        | A user's "connected apps" list |

**Non-obvious attributes:**

- Tokens are `mtoa_{id}.{secret}` (access) and `mtor_{id}.{secret}` (refresh): the grant id is
  embedded, so verification is a strongly consistent `GetItem` by `id` — never a hash GSI — for the
  same reason as `api_token`. Only the sha256 of each full token is stored
  (`access_token_hash`, `refresh_token_hash`).
- `resource` (S) — the audience the tokens are bound to (`<api base>/mcp`), checked on every use
- `client_id`, `client_name`, `redirect_uri`, `scope` (S) — what the user approved
- `instance_ids` (SS, optional) — the only instances the connection may reach, chosen on the consent
  screen; absent means every instance the user belongs to, now and later
- `read_only` (BOOL, only ever written `true`) — the connection can look but not change anything;
  absent means read and write
- `access_expires_at` (N) — 1 hour; `refresh_expires_at` (N) — 30 days, sliding on every refresh
  but never past `expires_at`
- `expires_at` (N) — absolute 90-day cap **and** the table's TTL attribute; also checked in
  application code, since TTL deletion can lag
- `last_used_at` (N) — absent until first use; throttled touch

Refresh rotation is a compare-and-swap on `refresh_token_hash`, so two concurrent refreshes with
the same token cannot both win.

---

### `{prefix}_api_token`

Instance-scoped integration credentials, format `mta_{id}.{secret}`, authorising exactly
`submitVerifiedTicket` for `instance_id` — see `auth::AuthInfo::ApiToken`'s doc comment and
CLAUDE.md's "API tokens" house rule.

| Attribute     | Type | Role                   |
| ------------- | ---- | ---------------------- |
| `id`          | S    | Hash key (PK) — nanoid |
| `instance_id` | S    | GSI hash key           |

**GSIs:**

| GSI                 | Hash key      | Sort key | Projection | Purpose                          |
| ------------------- | ------------- | -------- | ---------- | -------------------------------- |
| `instance_id-index` | `instance_id` | —        | ALL        | The token management page's list |

**No `token_hash` GSI, same as `user_token` above.** The token string carries its own
row id (`mta_{id}.{secret}`, not just an opaque secret), so verification (`auth::verify_token`'s
`mta_` branch) is a `GetItem` on `id` — no GSI, no eventual-consistency window — followed by a
constant-time comparison of the full presented token against the stored `token_hash`. This is the
same trade the `+t{ticket_id}.{reply_token}` reply tag makes, and for the same reason: a token
minted by `createApiToken` must authenticate on its very first use, which a GSI lookup cannot
promise.

**Non-obvious attributes:**

- `name` (S) — an admin-chosen label ("Zendesk sync"), shown on the management page
- `token_hash` (S) — sha256 of the _full_ token string (`mta_{id}.{secret}`), never the secret
  alone and never the secret itself, which exists in full only at issuance
- `enabled` (BOOL) — always written (unlike most bool flags in this schema, this is not an
  omit-optional-attributes presence marker); `updateApiToken` flips it, and `verify_token` checks
  it on every request, so disabling takes effect immediately, with nothing cached
- `created_at` (N)
- `created_by_user_id` (S) — the instance owner or superuser who minted it
- `last_used_at` (N) — absent until first use, same throttled-touch convention as
  `user_token.last_used_at`

**No expiry.** Unlike `user_token`/the requester submit token, this is a long-lived integration
credential — an external service configures it once and keeps using it. Revocation is
`updateApiToken(enabled: false)` or `deleteApiToken`, never a clock running out.

---

### `{prefix}_webauthn_credential`

| Attribute | Type | Role                   |
| --------- | ---- | ---------------------- |
| `id`      | S    | Hash key (PK) — nanoid |
| `user_id` | S    | GSI hash key           |

**GSIs:**

| GSI             | Hash key  | Sort key | Projection | Purpose                                                                           |
| --------------- | --------- | -------- | ---------- | --------------------------------------------------------------------------------- |
| `user_id-index` | `user_id` | —        | ALL        | Passkey login (discoverable-credential flow) and the settings page's passkey list |

`ALL`: both call sites need the full serialized credential (not just its id) — the login flow to
verify a signature, the settings page to render each passkey's metadata.

**Non-obvious attributes:**

- `passkey` (S) — the serialized `webauthn-rs` `Passkey`, opaque to everything except the
  `webauthn-rs` crate
- `name` (S) — user-supplied label, shown in the settings page
- `created_at` (N)
- `last_used_at` (N) — absent until first use

---

### `{prefix}_project`

A client/job a finance instance bills against — the first finance-only table. See CLAUDE.md's
"Finance" house rule. Billable items (below) and invoices (a later PR) each reference a project by id.

| Attribute     | Type | Role                   |
| ------------- | ---- | ---------------------- |
| `id`          | S    | Hash key (PK) — nanoid |
| `instance_id` | S    | GSI hash key           |

**GSIs:**

| GSI                 | Hash key      | Sort key | Projection | Purpose                              |
| ------------------- | ------------- | -------- | ---------- | ------------------------------------ |
| `instance_id-index` | `instance_id` | —        | ALL        | The projects list page's data source |

`ALL`, unpaginated read (`list_projects_by_instance`) — same reasoning as `inbound_address`/
`api_token`'s `instance_id-index`: an instance's clients/jobs are low-cardinality, not a
user-generated table, and every field is rendered directly from the list.

**Non-obvious attributes:**

- `name` (S) — required
- `client_id` (S) — required; the `{prefix}_client` row it bills. The client supplies the invoice's
  bill-to details, the default send address and the payment terms; a project holds none of them.
  `createProject`/`updateProject` refuse an archived client for a project that isn't already on it.
- `reference` (S) — optional (e.g. a site address distinct from the client's billing address).
  **Note for any future direct `UpdateExpression` on this table:** `reference` is a DynamoDB
  reserved keyword and must be aliased via `ExpressionAttributeNames` (`#ref`) in any update/
  condition/projection expression — a literal `reference = :v` fails with
  `ValidationException: ... reserved keyword: reference`. `update_project` already does this;
  don't regress it.
- `default_unit_price_cents` (N) — optional; the GST-exclusive rate a new billable item on this
  project gets when `createBillableItem` names no price.
- `brand_id` (S) — optional; the `instance.brands` entry its invoices go out under. Absent means
  the default brand (the instance's own settings). Changing it re-stamps the project's draft
  invoices' `brand_id` (`set_draft_invoice_brand`), never a finalized one's.
- `archived` (Bool) — only ever written `true`; absent means active, same omit convention as
  `instance.deleted`/`instance.gst_registered`. There is no delete in v1.
- `created_at`, `updated_at` (N)

Any member (owner or agent) of the finance instance can create/update a project — day-to-day
work, not an owner-only setting, unlike the instance's own finance settings above. Superusers get
no access (they don't pass `Member`) — the same superuser boundary tickets have always had.

---

### `{prefix}_client`

Who a finance instance bills: one row per client, shared by all of that client's projects.

| Attribute     | Type | Role                   |
| ------------- | ---- | ---------------------- |
| `id`          | S    | Hash key (PK) — nanoid |
| `instance_id` | S    | GSI hash key           |

**GSIs:**

| GSI                 | Hash key      | Sort key | Projection | Purpose                                |
| ------------------- | ------------- | -------- | ---------- | -------------------------------------- |
| `instance_id-index` | `instance_id` | —        | ALL        | The clients list and the client picker |

`ALL`, unpaginated (`list_clients_by_instance`) — same reasoning as `project`'s.

**Non-obvious attributes:**

- `name` (S) — required; printed as the invoice's bill-to name.
- `abn` (S), `address` (S, multi-line) — optional; printed under it.
- `email` (S) — optional; normalized lowercase. Where `sendInvoice`/`sendCreditNote` mail when not
  given recipients.
- `payment_terms_days` (N) — optional, `0..=365`; overrides `instance.payment_terms_days` for this
  client's invoices.
- `archived` (Bool) — only ever written `true`. An archived client takes no new projects; there is
  no delete.
- `created_at`, `updated_at` (N)

`updateClient` is a full replace (a blank optional field `REMOVE`s the attribute). A draft invoice
shows its client's details live; a finalized one has them frozen in its snapshot. Same guards as
`project`: any member, `NOT_FOUND` for missing and not-yours alike, superusers get nothing.

---

### `{prefix}_household_person`

Someone in a household instance's family: an account holder, or who a transaction was for.
Household-only (see CLAUDE.md's "Household" entry).

| Attribute     | Type | Role                   |
| ------------- | ---- | ---------------------- |
| `id`          | S    | Hash key (PK) — nanoid |
| `instance_id` | S    | GSI hash key           |

**GSIs:** `instance_id-index` (hash `instance_id`, ALL) — the people list, unpaginated (a family is
a handful of rows).

**Non-obvious attributes:**

- `name` (S) — required.
- `kind` (S) — `adult` \| `child`.
- `archived` (Bool) — only ever written `true`; hides the person from pickers. There is no delete:
  transactions will reference people.
- `created_at`, `updated_at` (N)

---

### `{prefix}_household_account`

One account (bank, card, loan, brokerage) of a household instance, in one currency.
Household-only.

| Attribute     | Type | Role                   |
| ------------- | ---- | ---------------------- |
| `id`          | S    | Hash key (PK) — nanoid |
| `instance_id` | S    | GSI hash key           |

**GSIs:** `instance_id-index` (hash `instance_id`, ALL) — the accounts list, unpaginated.

**Non-obvious attributes:**

- `name` (S), `institution` (S) — required. `institution` is a lowercase slug (`nab`, `chase`):
  imports choose their parser by it.
- `account_type` (S) — `transaction` \| `savings` \| `offset` \| `credit_card` \| `mortgage` \|
  `loan` \| `brokerage` \| `other` (`type` is a DynamoDB reserved word).
- `currency` (S) — ISO code, always written (`AUD` when not given).
- `account_number` (S) — optional; letters and digits only (spaces and `-` stripped). Unique within
  the instance — a pre-check against the instance's accounts, not a guarantee (same caveat as
  `instance.slug`).
- `card_endings` (SS) — optional; the last four digits of each card that draws on the account (a
  physical card and its wallet one differ), what a receipt prints. Absent when empty; unique within
  the instance (a pre-check, like `account_number`).
- `holder_person_ids` (SS) — optional; `household_person` ids, two for a joint account. Absent when
  empty.
- `offsets_account_id` (S) — optional; the `mortgage`/`loan` account of the same instance this
  deposit account offsets.
- `opened_on`, `closed_on` (S, `YYYY-MM-DD`) — optional; `closed_on` present means closed or no
  longer used, and hides the account from the default list. There is no delete.
- `notes` (S) — optional.
- `created_at`, `updated_at` (N)

Both tables: `update*` is a full replace (an absent optional field is `REMOVE`d); any member may
write; `NOT_FOUND` for a missing row and one in another instance alike; superusers get nothing.

---

### `{prefix}_household_fx_rate`

One day's exchange rate for one currency pair of a household instance, loaded from the Reserve
Bank of Australia's table F11.1 (see CLAUDE.md's "Household" entry). Household-only.

| Attribute | Type | Role                                                         |
| --------- | ---- | ------------------------------------------------------------ |
| `id`      | S    | Hash key (PK) — `{instance_id}#{pair}#{date}`                |
| `series`  | S    | GSI hash key — `{instance_id}#{pair}`                        |
| `date`    | S    | GSI sort key — `YYYY-MM-DD` (a DynamoDB reserved word: `#d`) |

**GSIs:** `series-date-index` (hash `series`, range `date`, ALL) — the on-or-before lookup (`date <=
:date`, descending, `Limit 1`) and the date-range listing.

**Non-obvious attributes:**

- The key is deterministic, so re-importing a date overwrites it: an idempotent upsert, written with
  `BatchWriteItem` (25 per request).
- `instance_id` (S), `pair` (S) — `AUDUSD` (base AUD, quote USD; the rate is USD per 1 AUD); the
  only supported pair for now.
- `rate` (S) — as published (`"0.6828"`); `rate_micros` (N) — `rate` × 1,000,000, the integer
  conversions use. Never a float.
- `source` (S) — e.g. `rba_f11`. `imported_at` (N) — Unix seconds.
- Weekends and holidays have no row; consumers look up the nearest earlier one. There is no delete.

---

### `{prefix}_household_import_batch`

One bank export imported into one household account (see CLAUDE.md's "Household" entry).
Household-only. Written `importing` when the import starts; finishing adds the result and sets
`complete`. Never deleted.

| Attribute     | Type | Role                        |
| ------------- | ---- | --------------------------- |
| `id`          | S    | Hash key (PK)               |
| `instance_id` | S    | GSI hash key                |
| `created_at`  | N    | GSI sort key — Unix seconds |

**GSIs:** `instance_id-created_at-index` (ALL) — an instance's imports, newest first.

**Non-obvious attributes:**

- `account_id` (S), `filename` (S), `file_sha256` (S) — hex sha256 of the file's bytes; `s3_key`
  (S) — the file itself, kept forever in the mail bucket under `household-imports/`.
- `parser` (S, `nab_csv`, `apple_card_ofx` or `capital_one_ofx`), `parser_version` (N), `header` (S, JSON array — the header row
  verbatim).
- `range_start`/`range_end` (S, `YYYY-MM-DD`) — the days the file is authoritative for; ends
  before any day the bank hadn't finished processing.
- `status` (S, a reserved word: `#st`) — `importing` | `complete`. `row_count` (N) — data rows,
  excluded ones included; `excluded` (S, JSON `[{line_no, reason}]`, absent when none).
- `opening_balance_cents`/`closing_balance_cents` (N, absent without a running balance).
- On completion: `inserted_count`, `existing_count`, `conflict_count` (N), `reconciliation` (S — `ok` | `mismatch` |
  `unchecked`), `reconciliation_detail` (S, absent when `ok`), `completed_at` (N).
- `uploaded_by_user_id` (S) — absent for CLI imports.

---

### `{prefix}_household_raw_row`

Every data row of an imported file, verbatim — the evidence behind each transaction. Never edited.

| Attribute  | Type | Role                                      |
| ---------- | ---- | ----------------------------------------- |
| `id`       | S    | Hash key (PK) — `{batch_id}#{line_no:06}` |
| `batch_id` | S    | GSI hash key                              |
| `line_no`  | N    | GSI sort key — the header is line 1       |

**GSIs:** `batch_id-line_no-index` (ALL) — a batch's rows in file order.

**Non-obvious attributes:** `cells` (S) — JSON array of the row's cells as the file had them. The
key is deterministic, so a resumed import rewrites the same rows.

---

### `{prefix}_household_txn`

One canonical, deduplicated transaction: what the bank's export says. Never edited (enrichment
will live beside these fields).

| Attribute         | Type | Role                                    |
| ----------------- | ---- | --------------------------------------- |
| `id`              | S    | Hash key (PK)                           |
| `account_id`      | S    | GSI hash key                            |
| `instance_id`     | S    | GSI hash key                            |
| `posted_key`      | S    | GSI sort key — `{posted_date}#{seq:04}` |
| `spread_end`      | S    | Sparse GSI sort key — see below         |
| `provisional_key` | S    | Sparse GSI sort key — see below         |

**GSIs:** `account_id-posted_key-index` and `instance_id-posted_key-index` (both ALL) — listings by
date, and an account's nearest transaction before/after a date (reconciliation).
`instance_id-spread_end-index` (ALL, **sparse**) — only transactions with a spread: a spending
report reads the ones whose spread reaches into its period (`spread_end >= from`), wherever they
were posted, and checks where each starts from the row itself.
`instance_id-provisional_key-index` (ALL, **sparse**) — only open provisional transactions (below).

**Non-obvious attributes:**

- `posted_date` (S), `amount_cents` (N, signed from the account's side), `currency` (S),
  `balance_after_cents` (N, absent when the export has none). `seq` orders a day's rows as they
  happened, so the running balance chains in `posted_key` order.
- `raw_description` (S, as the bank wrote it), `description_norm` (S — uppercased, whitespace
  collapsed). `bank_txn_type`, `bank_category`, `bank_merchant` (S, absent when blank).
- `fingerprint` (S) — first 32 hex digits of sha256(account, date, amount, normalised description);
  `fingerprint_version` (N); `occurrence_idx` (N) — how many earlier rows of the same file share
  the fingerprint (identical same-day rows).
- `batch_id` (S), `line_no` (N) — the import that first wrote it, and where.
- `spread_end` (S, `YYYY-MM-DD`, absent unless spread) — the last day any spread of the row covers:
  its own (`enrichment.spread.to`) or a split part's, whichever is latest. Derived from the
  enrichment and written (or `REMOVE`d) by every enrichment write, never on its own.
- `enrichment` (S, JSON, absent while empty) — what the transaction means: `kind`, `category`,
  `merchant_id`, `tags`, `beneficiary_person_id`, `essential`, `business`, `spread` (`{from, to}`, the inclusive days the payment covers — `household::spread`; a split part may carry its own), `event_id` (a `household_events` id; a row written before events had ids has the event's name under `event` instead, until `cli household migrate-events` moves it), and `prov`
  (per field: `source` `rule`|`llm`|`human`, `confidence` 0–100, `confirmed`, and `rule_id` when a
  rule set it). It also holds the row's links (`household::links`), each absent when unset:
  `transfer_txn_id` (the other side of a transfer; that row names this one), `refund_of_txn_id`
  (on a refund: its purchase), `refunded_by_txn_ids` (on a purchase: its refunds, kept in step
  with them and without provenance of its own) and `splits` (a list of `{amount_cents, note}`
  plus the values that differ from the row's own, summing to `amount_cents`), and
  `finance_link` (`{instance_id, kind, id}`: the finalized invoice this money paid, `kind`
  `invoice_payment`, or the expense it was, `kind` `expense`, in a finance instance — ids
  only, nothing of the record copied), and `aud_cents` (on a row in another currency: what
  it came to in AUD, exactly, off a receipt — a positive magnitude, signed like the row;
  reports use it in place of a converted figure). `prov` keys
  `transfer`, `refund`, `splits`, `finance` and `aud_amount` say who proposed each. `follow_up`
  (`{note?, flagged_at, flagged_by_user_id?}`) is a person's "ask me about this one" mark —
  not an enrichment field: it has no `prov` entry, and no proposal, rule or confirmation
  touches it. The only part of
  the row that changes after import. `enrichment_version` (N, absent until the first write) —
  bumped by every enrichment write, which is conditioned on it. A link's two rows are written in
  one `TransactWriteItems`, each conditioned on its own version.
- `superseded_at` (N), `superseded_by` (S, a conflict id) — set when a conflict's resolution
  replaced or removed it. Kept forever, but filtered out of every listing, overlap comparison and
  reconciliation neighbour.
- `provisional_match` (S, JSON, absent unless matched) — on an imported row: the provisional
  transaction matched to it (`{provisional_txn_id, confidence, matched_at, matched_by_user_id?,
before}`), `before` being the row's enrichment as it was, which an unmatch puts back.

**A manual ("provisional") row** — a purchase entered from its receipt before any export has it
(`household::provisional`) — is a row of this table with a different shape:

- `origin` (S) = `manual`; absent on an imported row.
- `expected_account_id` (S) **instead of `account_id`**, so the row is in no account's index and
  nothing that reasons about what a bank said (overlap, reconciliation neighbours, balance checks)
  can see it. Hydration reads either into the same field. **Optional**: absent when whoever
  entered it didn't know which account paid (matching it settles that); an imported row without
  `account_id` fails hydration.
- No `fingerprint`, `fingerprint_version`, `occurrence_idx`, `batch_id`, `line_no` or
  `balance_after_cents`. `posted_key` is `{date}#m{id}` (after the day's imported rows).
- `provisional_key` (S) = `posted_key`, present **only while it is open**; `REMOVE`d by a match or
  a void and put back by an unmatch.
- `source_ref` (S), `created_by_user_id` (S) — both optional.
- Matched: `superseded_at` (N) and `matched_txn_id` (S, the imported row that took its place).
  Voided: `superseded_at`, `voided_at` (N) and optionally `void_reason` (S). Either way the
  existing `superseded_at` filters keep it out of every listing and total.

---

### `{prefix}_household_import_key`

Uniqueness reservations, each written in one transaction with what it reserves
(`attribute_not_exists(id)`), so neither a file nor a transaction is ever imported twice.

| Attribute | Type | Role          |
| --------- | ---- | ------------- |
| `id`      | S    | Hash key (PK) |

- `{account_id}#file#{sha256}` → `batch_id` (S): the same file again finds its batch.
- `{account_id}#fp#{fingerprint}#{occurrence_idx}` → `txn_id` (S): an overlapping file skips it.
- `{instance_id}#manual#{sha256(source_ref)[..32]}` → `txn_id` (S): a provisional transaction
  entered from the same source again finds the first. One with no `source_ref` reserves
  `{instance_id}#manual#id#{txn_id}`.

---

### `{prefix}_household_conflict`

What a statement import couldn't settle on its own, until a member resolves it (see CLAUDE.md's
"Household" entry). Never deleted; resolving is one-way.

| Attribute     | Type | Role                                                               |
| ------------- | ---- | ------------------------------------------------------------------ |
| `id`          | S    | Hash key (PK) — `{batch_id}#{posted_date}` or `{batch_id}#balance` |
| `instance_id` | S    | GSI hash key                                                       |
| `created_at`  | N    | GSI sort key — Unix seconds                                        |

**GSIs:** `instance_id-created_at-index` (ALL) — an instance's conflicts, newest first.

**Non-obvious attributes:**

- `account_id`, `batch_id` (S); `kind` (S, a reserved word: alias it) — `missing_in_export` |
  `changed` | `balance_mismatch`; `posted_date` (S, absent for a balance mismatch); `detail` (S).
- `existing_txn_ids` (SS, absent when empty) — stored transactions the file disagrees with.
- `held` (S, JSON array, absent when empty) — the file's rows not inserted, with everything needed
  to insert them (fingerprint, occurrence, `posted_key`, amounts, bank fields).
- `resolution` (S — `ignore` | `insert` | `supersede`), `resolved_at` (N), `resolved_by_user_id`
  (S): absent while open. Resolving is one `TransactWriteItems`: this row (conditioned on
  `attribute_not_exists(resolution)`), any held rows inserted with their identity reservations,
  and the superseded transactions (conditioned on not already superseded).

---

### `{prefix}_household_merchant`

Who a household's transactions were with, under one name however the bank words it. Referred to
by `household_txn.enrichment.merchant_id`. Renamed, never deleted.

| Attribute     | Type | Role          |
| ------------- | ---- | ------------- |
| `id`          | S    | Hash key (PK) |
| `instance_id` | S    | GSI hash key  |

**GSIs:** `instance_id-index` (ALL) — every merchant of one instance.

**Non-obvious attributes:** `name` (S, a reserved word: alias it) — unique within the instance
ignoring case, checked by the resolver, not by a condition. `created_at`, `updated_at` (N).

---

### `{prefix}_household_rule`

"Transactions like this mean that": applied by code to new imports and on demand
(`household/rules.rs`). Disabled, never deleted.

| Attribute     | Type | Role          |
| ------------- | ---- | ------------- |
| `id`          | S    | Hash key (PK) |
| `instance_id` | S    | GSI hash key  |

**GSIs:** `instance_id-index` (ALL) — every rule of one instance (at most 500).

**Non-obvious attributes:**

- `name` (S, a reserved word: alias it); `priority` (N) — lower runs first, and per field the
  first matching rule wins; `disabled` (BOOL, only ever written `true`).
- `matcher` (S, JSON `db::RuleMatch`) — `description_contains`, `bank_txn_type`, `bank_category`
  (all normalised like `household_txn.description_norm`), `account_id`, `amount_min_cents`,
  `amount_max_cents`; absent keys aren't conditions.
- `set_values` (S, JSON `db::EnrichmentPatch`) — the enrichment values it sets.

---

### `{prefix}_household_enrichment_event`

Append-only history of every change to a transaction's enrichment, written in the same
`TransactWriteItems` as the change.

| Attribute    | Type | Role                        |
| ------------ | ---- | --------------------------- |
| `id`         | S    | Hash key (PK)               |
| `txn_id`     | S    | GSI hash key                |
| `created_at` | N    | GSI sort key — Unix seconds |

**GSIs:** `txn_id-created_at-index` (ALL) — one transaction's history, newest first.

**Non-obvious attributes:**

- `instance_id` (S); `action` (S, a reserved word: alias it) — `propose` | `confirm`; `source`
  (S) — `rule` | `llm` | `human`; `confidence` (N, absent for a confirmation).
- `fields` (SS, absent when empty) — the enrichment fields that changed (`transfer`, `refund` and
  `splits` among them).
- `after` (S, JSON) — the whole enrichment after the change, links included. `actor_user_id` (S).
- A link or unlink writes one row per transaction it changed, in the same transaction as both.

---

### `{prefix}_household_receipt`

The evidence for one household transaction (see CLAUDE.md's "Receipts" entry): a file, what it
says, or both. Attached to an imported transaction and a provisional one alike. Never deleted.

| Attribute | Type | Role                                         |
| --------- | ---- | -------------------------------------------- |
| `id`      | S    | Hash key (PK)                                |
| `txn_id`  | S    | GSI hash key — the transaction it belongs to |

**GSIs:** `txn_id-index` (ALL) — one transaction's receipts (at most 10 live ones). `instance_id-index`
(ALL) — every receipt of a household, for marking which transactions have one
(`householdReceiptCounts`) and for the transaction search; removed ones are filtered by the reader.

**Non-obvious attributes:**

- `instance_id` (S), `created_at`, `updated_at` (N), `created_by_user_id` (S).
- The file, all four absent for a receipt that is its text alone: `s3_key` (S —
  `household-receipts/{instance_id}/{nanoid}/{filename}` in the mail bucket, kept for good),
  `filename`, `content_type` (S), `size` (N, a reserved word).
- What it says, each optional: `text` (S, a reserved word — the transcription, ≤ 20,000 chars),
  `merchant_name`, `purchased_on` (S), `total_cents` (N — a magnitude, as printed), `currency` (S).
- `item_count` (N, absent = 0) — how many `household_receipt_item` rows it has, `{id}#001`….
- `removed_at` (N) — set when it is taken off its transaction: kept, out of every listing and
  search.
- `origin_txn_id` (S) — the provisional transaction it arrived on, once that was matched and the
  receipt moved to the bank transaction; where it returns if the match is undone.

---

### `{prefix}_household_receipt_item`

One line of a receipt's item list. The list is replaced whole and adds up to the receipt's
`total_cents`. Evidence only: no report reads it (a transaction's split is what counts).

| Attribute     | Type | Role                                     |
| ------------- | ---- | ---------------------------------------- |
| `id`          | S    | Hash key (PK) — `{receipt_id}#{line:03}` |
| `instance_id` | S    | GSI hash key                             |
| `date_key`    | S    | GSI sort key — `{date}#{id}`             |

**GSIs:** `instance_id-date_key-index` (ALL) — an instance's lines by date; a search by name
queries a date range with a `contains(name_norm, …)` filter per word, so it reads the whole range.
The transaction search (`household/search.rs`) reads every line of the instance.

**Non-obvious attributes:**

- `receipt_id` (S), `line` (N, 1-based), `date` (S — the receipt's `purchased_on`, else its
  transaction's posted date when the list was written).
- `kind` (S, a reserved word) — `product` | `discount` | `tax` | `tip` | `surcharge` | `shipping` |
  `rounding` | `other`. `name` (S, a reserved word), `name_norm` (S — uppercased, whitespace
  collapsed, like `household_txn.description_norm`).
- `amount_cents` (N — as printed: positive for something charged, negative for a discount);
  `quantity_hundredths`, `unit_price_cents` (N), `unit` (S, a reserved word) — all optional.
- A line's row can outlive its receipt's list for a moment (the list is put, then lines past the
  new count deleted, then `item_count` written — not one transaction, repeatable): readers ignore
  a line numbered past its receipt's `item_count`.

---

### `{prefix}_household_balance_check`

A closing balance someone read off a statement for one household account on one day (see
CLAUDE.md's "Household" entry). Whether it agrees with the transactions is derived on read, never
stored. One of the two household tables with a delete (the other is `household_holding`).

| Attribute     | Type | Role                                          |
| ------------- | ---- | --------------------------------------------- |
| `id`          | S    | Hash key (PK) — `{account_id}#{date}`         |
| `instance_id` | S    | GSI hash key                                  |
| `date`        | S    | GSI sort key — `YYYY-MM-DD` (a reserved word) |

**GSIs:** `instance_id-date-index` (ALL) — an instance's balance checks, oldest date first.

**Non-obvious attributes:**

- `account_id` (S); `balance_cents` (N) — signed from the account's perspective (money owed is
  negative).
- `note` (S, optional, ≤ 200 chars), `recorded_by_user_id` (S), `created_at` (N). Recording the
  same account and day again replaces the whole row.

---

### `{prefix}_household_holding`

One security owned by one person of a household, or jointly by several, with its whole history (see
CLAUDE.md's "Investments" entry). Units, parcels, cost base, gains and returns are derived from the
history on every read, never stored. Deletable only while it has no history.

| Attribute     | Type | Role                   |
| ------------- | ---- | ---------------------- |
| `id`          | S    | Hash key (PK) — nanoid |
| `instance_id` | S    | GSI hash key           |

**GSIs:** `instance_id-index` (ALL) — an instance's holdings. It only says which ids there are: the
rows a write is checked against are then read consistently by id.

**Non-obvious attributes:**

- `owner_person_ids` (S, JSON array) — `household_person` ids: one is an individual holding, two or more a
  joint one in equal shares. Fixed, like `currency` (S), once there is a history.
- `symbol` (S) — uppercase; unique per set of owners in the instance. `account_id`, `notes` (S,
  optional).
- `events` (S, JSON `Vec<db::HoldingEvent>`, omitted when empty, at most 600) — each with an `id`,
  a `date`, a `kind` and that kind's values: money in integer cents of the holding's currency,
  units in hundred-millionths, unit prices and exchange rates in millionths. Kept in the order
  recorded; replayed in date order.
- `price_date` (S) and `price_micros` (N) — the newest price recorded and its day, present
  together or not at all.
- `version` (N) — bumped by every write; each write replaces the whole row, conditioned on the
  version it was read at. Several holdings (a residency change) are written in one
  `TransactWriteItems`.

---

### `{prefix}_billable_item`

One line of work recorded against a project, later collected onto an invoice. See CLAUDE.md's
"Finance" house rule for the money rules.

| Attribute     | Type | Role                                         |
| ------------- | ---- | -------------------------------------------- |
| `id`          | S    | Hash key (PK) — nanoid                       |
| `instance_id` | S    | GSI hash key (denormalised from the project) |
| `project_id`  | S    | GSI hash key                                 |
| `date`        | S    | GSI sort key — `YYYY-MM-DD`                  |

**GSIs:**

| GSI                      | Hash key      | Sort key | Projection | Purpose                                                            |
| ------------------------ | ------------- | -------- | ---------- | ------------------------------------------------------------------ |
| `instance_id-date-index` | `instance_id` | `date`   | ALL        | The instance-wide billable items list                              |
| `project_id-date-index`  | `project_id`  | `date`   | ALL        | One project's items (project page; the pool an invoice draws from) |

Both are read newest `date` first (`ScanIndexForward = false`), keyset-paginated with a
`{date}:{id}` cursor — shaped like the ticket cursor. The cursor plus the listing's own scope (which
supplies the GSI hash value) is everything an `ExclusiveStartKey` on either index needs: `id`, the
hash attribute, and `date`. Items sharing a date come back in DynamoDB's index order for equal sort
keys (effectively by `id`) — stable across pages, but not creation order.

`ALL` because every field is rendered in the list, and the unbilled/billed filter runs as a
`FilterExpression` over projected rows: `attribute_not_exists(invoice_id)` /
`attribute_exists(invoice_id)`. DynamoDB applies `Limit` **before** the filter, so a filtered page
can come back short or empty while matches remain; `list_billable_items` keeps querying until the
page is full or the index is exhausted, and `billable_items_dynamodb_local.rs` pins that down.

**Non-obvious attributes:**

- `date` (S) — `YYYY-MM-DD`, always the canonical zero-padded form (`finance::validate_item_date`
  rejects `2026-8-1`), since the sort key's string order must be the date order. **`date` is a
  DynamoDB reserved word:** any update/condition/filter/key expression must alias it via
  `ExpressionAttributeNames` (`#d`), like `project.reference`. Raw attribute names in an
  `Item`/`Key`/`ExclusiveStartKey` map need no alias.
- `description` (S) — trimmed, non-empty, ≤ 2000 chars, may be multi-line (lines starting `* ` or
  `- ` render as bullets on the invoice)
- `quantity_hundredths` (N) — quantity × 100 (`150` = 1.5), `0 < q ≤ 100,000,000`
- `unit_price_cents` (N) — GST-exclusive, `0 ≤ p ≤ 1,000,000,000`
- `unit` (S) — optional, ≤ 20 chars (`hrs`, `m²`); printed after the quantity. **A DynamoDB
  reserved word** — aliased `#unit`.
- `kind` (S) — optional; only ever `discount`, absent for an ordinary charge. A discount line is a
  fixed amount off: stored as `quantity_hundredths = 100` and a positive `unit_price_cents` (the
  amount), with no `unit`; `db::BillableItem::amount_cents` returns it negative, and it reduces the
  GST base unless it's `gst_free`. Finalizing refuses an invoice whose subtotal or taxable
  subtotal would go below zero (`finance::snapshot::check_discounts`).
- `invoice_id` (S) — optional; absent means unbilled. Set by the transactional attach path
  (`createInvoice`/`addInvoiceItems`, `db::Handler`'s `create_invoice`/`add_invoice_items` — which
  also `Put` a `newItems` line with it already set, in the same transaction) and
  cleared by the transactional detach path (`removeInvoiceItems`/`deleteInvoice`), always together
  with the owning `{prefix}_invoice` row's `item_ids` — see that table's entry below. `delete`
  stays conditional on `attribute_not_exists(invoice_id)` regardless of the invoice's own status
  (an item on any invoice, draft or finalized, can't be deleted); `update` is conditional on either
  that (unbilled) or, when the item is on a _draft_ invoice, on the invoice still being a draft
  (checked atomically in the same transaction that bumps the invoice's `version` — see
  `db::Handler::update_billable_item`'s doc comment).
- `gst_free` (Bool) — only ever written `true`; no GST on this line even when the instance is
  GST-registered.
- `source_expense_id` (S) — optional; set only by `rebillExpense`, together (one transaction)
  with the expense's `billable_item_id`. Deleting such an item clears that link in the same
  transaction; a plain delete is conditioned on `attribute_not_exists(source_expense_id)`.
- `created_by_user_id` (S), `created_at`, `updated_at` (N)

The line amount is **not stored** — the API derives it (round-half-up of `quantity_hundredths ×
unit_price_cents / 100`, negated for a discount) on every read. At the bounds it reaches 10^15 cents, above GraphQL's
32-bit `Int` but exact as a JSON number in JS (under 2^53); it is served as a JSON number.

Any member (owner or agent) of the finance instance can create/update/delete items; superusers get
no access.

---

### `{prefix}_invoice`

A project's billable items collected for billing — see CLAUDE.md's "Finance" house rule for the
domain rules (snapshot-on-finalize, strict finality, the transactional attach/detach machinery).

| Attribute     | Type | Role                     |
| ------------- | ---- | ------------------------ |
| `id`          | S    | Hash key (PK) — nanoid   |
| `instance_id` | S    | GSI hash key             |
| `project_id`  | S    | GSI hash key             |
| `list_key`    | S    | GSI sort key (both GSIs) |

**GSIs:**

| GSI                          | Hash key      | Sort key   | Projection | Purpose                               |
| ---------------------------- | ------------- | ---------- | ---------- | ------------------------------------- |
| `instance_id-list_key-index` | `instance_id` | `list_key` | ALL        | The instance-wide invoices list       |
| `project_id-list_key-index`  | `project_id`  | `list_key` | ALL        | One project's invoices (project page) |

`list_key` orders invoices by **issue date**, so an imported invoice dated last year lands where it
belongs rather than at the top: `{issue_date}#{number:010}` once finalized
(`db::issued_list_key`), and `{created YYYY-MM-DD}#draft#{created_at:012}` for a draft
(`db::draft_list_key`), rewritten by the finalize write. Both read newest first
(`ScanIndexForward = false`), keyset-paginated with a `{list_key}:{id}` cursor (`list_key` holds no
`:`). `ALL`: the list's
DRAFT/UNPAID/PAID filter (below) runs as a `FilterExpression` over the projected rows, and
`list_invoices` follows `list_billable_items`'s "no `Limit` on a filtered query, keep querying
until the page is full or the index is exhausted" rule for the same reason.

**`status`, `number`, `version`, and `snapshot` are all DynamoDB reserved words** — every
expression that names one aliases it (`#status`, `#num`, `#v`, `#snap` respectively). Raw
attribute names in an `Item`/`Key`/`ExclusiveStartKey` map need no alias, same exception as
`date`/`reference` elsewhere in this schema.

**Non-obvious attributes:**

- `status` (S) — `draft` or `finalized`. **Strictly one-way**: nothing ever writes `finalized` ->
  `draft` — no void, no un-finalize. What a finalized invoice's row can still change is listed
  under `pdf_s3_key` below.
- `version` (N) — optimistic-concurrency counter, starting at 1. Bumped by every write that touches
  `item_ids` (attach/detach) and by editing an item that sits on this (draft) invoice
  (`update_billable_item`'s transactional path) — so a `finalizeInvoice` that read a `version`
  before either kind of change fails its own conditional write cleanly instead of freezing a
  snapshot that's already stale. See "Known issues and risks" for the gap this (deliberately)
  still leaves in the _numbering_, not in `version` itself.
- `item_ids` (SS) — the authoritative set of items on this invoice; absent (empty) is the only way
  a String Set represents "no items". `createInvoice` requires at least one item to start with (existing or new), but
  `removeInvoiceItems` may empty a draft afterward (finalizing one is refused instead). Every
  `{prefix}_billable_item` row whose `invoice_id` equals this row's `id` must appear here, and vice
  versa — enforced structurally by the transactional writes, never by a separate consistency pass.
- `created_by_user_id` (S), `created_at`, `updated_at` (N)
- `number` (N) — optional; absent for a draft. Assigned exactly once, at finalization, from
  `{prefix}_counter`'s `last_invoice_number` (see that table's entry) — the next in sequence, or
  any unused number an owner gives `finalizeInvoice(number:)`. Unique per instance, enforced by the
  number's reservation row in `{prefix}_counter`.
- `display_number` (S) — optional; absent for a draft. The number as printed, formatted by the
  instance's number format (`db::NumberFormat::invoice`, e.g. `INV-0042`) and frozen at
  finalization, so a later format change never relabels it.
- `reference` (S) — optional; the client's PO or reference for this invoice, editable on a draft
  (`createInvoice`, `updateInvoiceDetails`). The snapshot prints it, else the project's
  `reference`. A reserved word (`#ref`).
- `notes` (S) — optional, ≤ 2000 chars; printed above the payment details. Editable on a draft only.
  `updateInvoiceDetails` is conditioned on `status = draft` and bumps `version`.
- `issue_date` (S) — optional; `YYYY-MM-DD`. Absent for a draft; set once, at finalization, never
  changed afterward.
- `snapshot` (S) — optional; JSON (`finance::snapshot::InvoiceSnapshot`, see `schema_version` below).
  Absent for a draft (whose printable content is instead built live,
  `finance::snapshot::build_snapshot`, from the project/instance/items as they currently stand).
  Set once, at finalization, and never touched again — this is the entire mechanism behind "a
  project/settings edit after finalize never changes an already-finalized invoice".
- `total_cents` (N) — optional; absent for a draft. Denormalised from the snapshot (rather than
  parsed out of the JSON on every list read) so the invoices list can show/sort by it cheaply.
- `finalized_at` (N), `finalized_by_user_id` (S) — optional; absent for a draft.
- `settled_date` (S) — optional; `YYYY-MM-DD`. Absent means a balance is still owed. See below;
  never printed on the invoice itself.
- `pdf_s3_key` (S) — optional; absent until `downloadInvoicePdf` has rendered this invoice's PDF at
  least once. Set exactly once, by `db::Handler::set_invoice_pdf_key` (condition `status =
finalized`), to `invoices/{instance_id}/{id}/Invoice-{displayNumber}.pdf` — see `storage.rs`'s
  key-layout doc comment. Rendering is deterministic from `snapshot` (content, layout and page
  count — not quite the file's raw bytes; see `api/src/finance/pdf.rs`'s doc comment for why),
  so this is an unconditional `SET`, not an `attribute_not_exists` guard: a concurrent
  double-render just writes the same key twice, with two equally correct renderings of the same
  invoice, never a real race. Along with `settled_date`, `payments`, `credited_*`, `version` and
  `sent_*`, the only attributes that may still change on a finalized invoice.

- `due_date` (S) — optional; `YYYY-MM-DD`, set once at finalization (explicit, or issue date +
  payment terms) and frozen into the snapshot too. Drives the OVERDUE filter
  (`due_date < :today`, UTC).
- `gst_cents` (N) — optional; absent for a draft. Denormalised from the snapshot like
  `total_cents`, for reports.
- `payments` (S) — optional; a JSON array of `db::InvoicePayment` (`id`, `date`, `amount_cents`,
  `note`, `recorded_by_user_id`, `recorded_at`), absent when there are none. Written only by
  `set_invoice_payments`, conditioned on `status = finalized AND version = :expected` and bumping
  `version`, together with the recomputed `settled_date`. At most 100 entries.
- `credited_cents`, `credited_gst_cents` (N) — optional (absent = 0); the GST-inclusive total and
  GST of every credit note against this invoice, `ADD`ed by `create_credit_note`'s transaction.
- `sent_at` (N), `sent_to` (SS) — optional; when `sendInvoice` last mailed it, and to whom.
- `brand_id` (S) — optional (absent = the default brand); the brand it goes out under, copied from
  its project. Written when the draft is created, re-stamped by `set_draft_invoice_brand`
  (conditioned `status = draft`) whenever the project changes brand, and stamped once more by
  `finalize_invoice` in the same write as the snapshot — after which it never changes. It's what
  `invoices(brandId:)` filters on (a `FilterExpression`); a draft's displayed brand is read live
  from its project.

**`settled_date`**: present exactly when `total_cents − credited_cents − Σ payments ≤ 0`, dated
by whatever settled it — see CLAUDE.md's "Due dates, payments and credit notes" house rule. Every
UNPAID/PAID/OVERDUE filter reads it.

Snapshot `schema_version` is 4. It carries `due_date`, per-line `gst_free`, `unit` and `discount`,
`seller.legal_name` (set when the invoice went out under a brand whose name differs from the legal
name), the invoice's `notes`, and the `credit_note` block a credit note's snapshot carries. Earlier
versions never reached production data that survives (the finance tables were wiped when 4
shipped), so nothing parses them specially; v4 also dropped `no_gst_note`, which renderers derive
from `gst_registered`.

**Attach/detach/finalize/delete use `TransactWriteItems`** (`Put`/`Update`/`Delete` items only — IAM has no
`TransactWriteItems` action; each item is authorised by the existing `PutItem`/`UpdateItem`/
`DeleteItem` grants, and with no `ConditionCheck` no `dynamodb:ConditionCheckItem` grant is needed)
across this table and
`billable_item` together, via a small `transact_write` helper in `dynamodb.rs` — the first use of
DynamoDB transactions in this codebase. `finalizeInvoice`'s write is a transaction too, but not
with the items — by the time it runs, every item's `invoice_id` already points at this invoice
(from the moment it was attached) — with the number's reservation row in `{prefix}_counter` (see
that table's entry). Both are `Update` items, so `UpdateItem` grants authorise it. The same write
sets `number`, `display_number`, `issue_date`, `due_date`, `snapshot`, the totals and the issued
`list_key`.

Any member (owner or agent) of the finance instance can create/attach/detach/delete a draft, and
finalize or mark paid; superusers get no access — same boundary as `project`/`billable_item`.

---

### `{prefix}_credit_note`

An adjustment/credit note against one finalized invoice — see CLAUDE.md's "Due dates, payments and
credit notes" house rule. Never updated after it's issued, except to cache its PDF key and record a
send; never deleted.

| Attribute     | Type | Role                     |
| ------------- | ---- | ------------------------ |
| `id`          | S    | Hash key (PK) — nanoid   |
| `instance_id` | S    | GSI hash key             |
| `invoice_id`  | S    | GSI hash key             |
| `list_key`    | S    | GSI sort key (both GSIs) |

**GSIs:**

| GSI                          | Hash key      | Sort key   | Projection | Purpose                                        |
| ---------------------------- | ------------- | ---------- | ---------- | ---------------------------------------------- |
| `instance_id-list_key-index` | `instance_id` | `list_key` | ALL        | The instance-wide list; reports and CSV export |
| `invoice_id-list_key-index`  | `invoice_id`  | `list_key` | ALL        | One invoice's credit notes (the invoice page)  |

`list_key` is `{issue_date}#{number:010}`, as for a finalized invoice.

**Non-obvious attributes:**

- `project_id` (S) — denormalised from the invoice.
- `number` (N) — from `counter.last_credit_note_number`, or any unused number an owner gives
  `issueCreditNote(input: { number })`. Unique per instance through its reservation row in
  `{prefix}_counter`, written in the same transaction. A reserved word (`#num`).
- `display_number` (S) — the number as printed (`db::NumberFormat::credit_note`, default
  `CN-001`), frozen at issue.
- `issue_date` (S) — `YYYY-MM-DD`, not before the invoice's issue date.
- `reason` (S) — required, ≤ 500 chars; printed.
- `snapshot` (S) — frozen `InvoiceSnapshot` JSON with its `credit_note` block set, built from the
  invoice's own snapshot. A reserved word (`#snap`).
- `subtotal_cents`, `gst_cents`, `total_cents` (N) — denormalised from the snapshot.
- `pdf_s3_key` (S) — optional; `credit-notes/{instance_id}/{id}/Credit-Note-{display_number}.pdf` once
  rendered.
- `sent_at` (N), `sent_to` (SS) — optional; the last `sendCreditNote`.
- `created_by_user_id` (S), `created_at` (N)
- `brand_id` (S) — optional (absent = the default brand); copied from its invoice's at issue,
  never changed.

Written by `create_credit_note` in one `TransactWriteItems` with the invoice's `Update` and the
number's reservation row (`Put` + two `Update`s, no `ConditionCheck`, so the existing IAM grants
cover it).

---

### `{prefix}_message_delivery`

What SES reported for one recipient of one customer-facing ticket message — see CLAUDE.md's "Ticket
mail delivery tracking". Written only by the worker Lambda (`ticket_delivery::apply`), as an
upsert conditioned on `delivery_rank`, so status only moves forward. Never deleted.

| Attribute   | Type | Role                                       |
| ----------- | ---- | ------------------------------------------ |
| `id`        | S    | Hash key (PK) — `{ses_message_id}#{email}` |
| `ticket_id` | S    | GSI hash key                               |

**GSIs:**

| GSI               | Hash key    | Sort key | Projection | Purpose                                  |
| ----------------- | ----------- | -------- | ---------- | ---------------------------------------- |
| `ticket_id-index` | `ticket_id` | —        | ALL        | Every delivery row for a ticket's thread |

**Non-obvious attributes:**

- `ses_message_id` (S) — SES's bare message id; the matching `ticket_message.rfc_message_id` is
  `<{ses_message_id}@{region}.amazonses.com>`.
- `email` (S) — lowercased recipient.
- `delivery_status` (S) — `delayed`/`delivered`/`bounced`/`rejected`/`complained`; `delivery_rank`
  (N) — its forward-only rank; `delivery_detail` (S) — optional reason; `updated_at` (N) — the
  event's time.
- **Engagement rows** — one per message, `id = {ses_message_id}` (no `#email`, and no `email`
  attribute, which is how hydration tells them apart): `ticket_id`, `ses_message_id`, and
  optional `first_opened_at`/`first_clicked_at` (N), each written by
  `record_message_engagement` only if absent or later than the new time. Per message because all of
  a message's recipients share one tracking pixel.

---

### `{prefix}_broadcast`

One announcement email sent from a support instance to a list of addresses, one copy per recipient —
see CLAUDE.md's "Broadcasts" entry. Written by `sendBroadcast` (`Put`, every recipient `pending`),
then by the worker Lambda: each paced batch (`broadcast_send`) claims, sends and records its
recipients one `UpdateItem` at a time and records its progress, and SES delivery events arrive
through `broadcast_events`. A **draft** (`saveBroadcastDraft`) is a row with `status = draft`:
replaced whole by each save (`Put` conditioned on `#status = :draft`), deletable
(`deleteBroadcastDraft`, same condition), and turned into a sent broadcast exactly once by
`sendBroadcastDraft` (`start_broadcast_draft`: `REMOVE #status`, final `recipients`,
`created_at`/`next_batch_at` = now, same condition). A sent broadcast is never deleted.

| Attribute     | Type | Role                   |
| ------------- | ---- | ---------------------- |
| `id`          | S    | Hash key (PK) — nanoid |
| `instance_id` | S    | GSI hash key           |
| `created_at`  | N    | GSI sort key           |

**GSIs:**

| GSI                            | Hash key      | Sort key     | Projection | Purpose                                    |
| ------------------------------ | ------------- | ------------ | ---------- | ------------------------------------------ |
| `instance_id-created_at-index` | `instance_id` | `created_at` | ALL        | The Broadcast page's history, newest first |

**Non-obvious attributes:**

- `from_address`, `reply_to` (S) — the sending address (any local part on one of the instance's
  inbound-address domains) and where replies go (an address that routes back to the instance, never
  carrying a `+t…` reply tag).
- `from_name` (S) — optional; omitted when blank.
- `subject`, `created_by_user_id` (S), `created_at` (N) — for a sent broadcast, when it was queued
  (a draft's is when it was started, and moves to the send time when it's sent).
- `body_text` (S) — the plain-text body. Required for a plain-text broadcast; on an HTML one, the
  owner's own plain-text alternative, **absent** when they wrote none (one is then derived from the
  HTML at send time, `broadcast_html::html_to_text`). Absent reads as empty.
- `body_html` (S) — an HTML broadcast's body, already processed by `broadcast_html::process`
  (sanitized; uploaded images rewritten to their `https://{web}/email-assets/…` URLs). Absent on a
  plain-text broadcast. At most 100 KB (`broadcast_html::MAX_HTML_BYTES`, `body_text` included) so
  the row stays inside DynamoDB's 400 KB limit next to up to 500 recipient maps.
- `status` (S) — `draft`, or **absent** once sent (and on every row from before drafts). A reserved
  word: alias it (`#status`).
- `last_test_sent_at` (N) — when `sendBroadcastTest` last mailed a test copy of the draft; absent if
  never, and dropped by every save (the `Put` doesn't carry it), since that test no longer shows the
  current content.
- `send_seq` (N) — the `seq` of the next `BroadcastBatch` job expected; a batch advances it
  (`set_broadcast_progress`, conditioned `send_seq <= seq`) and a job below it is a duplicate.
  Absent on rows from before background sending (read as 0).
- `next_batch_at` (N) — epoch seconds the next batch is due. **Present exactly while the broadcast
  is still sending**; removed (never nulled) by the batch that leaves nothing `pending`.
- `recipients` (L of M) — one map per recipient, in the order given, **updated in place by index**
  (`recipients[i].…`). Each has `email` and `send_status` (`pending`/`sending`/`sent`/`failed`/
  `suppressed` — `sending` is a batch's conditional claim, from `pending` only, taken before the
  copy is sent, and one left behind by a crash is never retried; `suppressed` is an address on
  `email_suppression`, never sent) plus, when set, `provider_message_id`, `error` (a reserved word — `#err`), and the
  provider-reported `delivery_status` (`delayed`/`delivered`/`bounced`/`rejected`/`complained`),
  `delivery_rank`, `delivery_detail` and `delivery_updated_at` (written only by
  `set_broadcast_delivery`), and `first_opened_at`/`first_clicked_at` (N, written only by
  `set_broadcast_engagement`, keeping the earliest). The two halves are written by different processes and never touch each
  other's keys. `delivery_rank` (`db::BroadcastDeliveryStatus::rank`) is the condition that keeps a
  late, less-final event (a `DeliveryDelay` after the `Bounce`) from overwriting a final one.

An SES event finds its row and list index from the `broadcast_id`/`broadcast_recipient` message
tags every broadcast send carries — a `GetItem`-shaped update by primary key, no GSI. The events
arrive on the shared `toolbox-mail-feedback` stream (`ses_events`).

---

### `{prefix}_expense`

Money a finance instance spent — a purchase, or a cents-per-km vehicle trip — optionally against
one of its projects. See CLAUDE.md's "Expenses" house rule. Linked to an invoice only indirectly,
through the billable item `rebillExpense` makes from it.

| Attribute     | Type | Role                        |
| ------------- | ---- | --------------------------- |
| `id`          | S    | Hash key (PK) — nanoid      |
| `instance_id` | S    | GSI hash key                |
| `project_id`  | S    | GSI hash key — **optional** |
| `date`        | S    | GSI sort key — `YYYY-MM-DD` |

**GSIs:**

| GSI                      | Hash key      | Sort key | Projection | Purpose                                                                                                   |
| ------------------------ | ------------- | -------- | ---------- | --------------------------------------------------------------------------------------------------------- |
| `instance_id-date-index` | `instance_id` | `date`   | ALL        | The expenses page; the per-person financial-year km total (`date BETWEEN`)                                |
| `project_id-date-index`  | `project_id`  | `date`   | ALL        | One project's expenses. **Sparse**: an expense with no project has no `project_id` and never appears here |

Read and paginated exactly like `billable_item`'s (newest first, `{date}:{id}` cursor). The
optional category filter is a `FilterExpression`, so `list_expenses` follows the same "keep querying
until the page is full" rule. `sum_vehicle_km_tenths` walks the caller's trips in one financial year
(`instance_id = :i AND #d BETWEEN :from AND :to`, filtered to `category = vehicle_km AND
created_by_user_id = :me`) — bounded by one person's trips in one year.

**Non-obvious attributes:**

- `date` (S) — canonical `YYYY-MM-DD` (`finance::validate_item_date`); a reserved word, aliased `#d`.
- `category` (S) — one of a fixed list (`db::ExpenseCategory::as_str`, e.g. `materials`,
  `vehicle_km`), each reporting under one line of the ATO business schedule (`tax_label`, derived,
  not stored). `rent_utilities`, from before it was split into `rent` and `utilities`, still reads
  as `utilities`. `vehicle_km` decides the row's shape: a trip carries `distance_tenths_km` and
  `rate_cents_per_km` and never `supplier`/`total_cents`/`gst_cents`/`business_use_percent`/
  `gst_not_claimable`; every other category is the
  reverse. `updateExpense` can change category, and `REMOVE`s whichever set no longer applies.
- `supplier` (S) — purchases only; trimmed, ≤ 200 chars.
- `total_cents` (N) — purchases only; **GST-inclusive** (what was paid), `0 < a ≤ 1,000,000,000`.
- `gst_cents` (N) — optional, purchases only; the GST included in `total_cents`,
  `0 ≤ g ≤ total_cents`. Absent means GST-free.
- `business_use_percent` (N) — optional, purchases only, `1..=99`; absent means 100% business use.
  The GST report counts only this share of the purchase (G11) and of its GST (1B).
- `gst_not_claimable` (Bool) — optional, purchases only, only ever written `true`: GST was paid but
  can't be claimed (e.g. entertainment). Its purchase still counts in G11; its GST never counts in
  1B.
- `asset` (Bool) — optional, purchases only, only ever written `true`: a depreciating asset, listed
  apart from expenses and counted in G10 (capital purchases) instead of G11. An update without it
  `REMOVE`s it.
- `distance_tenths_km` (N) — trips only; km × 10, `0 < d ≤ 50,000` (5,000 km).
- `rate_cents_per_km` (N) — trips only; the ATO rate for the trip date's financial year
  (`finance::vehicle::ATO_RATES`), looked up on every write and stored, so a later table change
  never alters a saved trip. A trip's amount is **not stored** — derived as round-half-up(`distance
× rate / 10`) on read.
- `description` (S) — optional for a purchase; required for a trip (its business purpose). ≤ 2000.
- `project_id` (S) — optional; absent (never `Null`) when the expense isn't for a project.
- `brand_id` (S) — optional (absent = the default brand); set directly, independent of the
  project's (the web form just defaults to it). `expenses(brandId:)` filters on it with a
  `FilterExpression`, ANDed with the category filter.
- `billable_item_id` (S) — optional; the item `rebillExpense` made from it (see
  `billable_item.source_expense_id`). `delete_expense` is conditioned on its absence.
- `receipts` (S) — optional; a JSON array of `db::ExpenseReceipt` (`id`, `s3_key`, `filename`,
  `content_type`, `size`, `uploaded_at`), at most `db::MAX_EXPENSE_RECEIPTS` (10), absent when
  empty. Each file is at `receipts/{instance_id}/{id}/…`. Written only by
  `set_expense_receipts`, conditioned on the stored string the caller read (`CONFLICT` otherwise),
  like `instance.brands`.
- `created_by_user_id` (S) — whoever logged it; also whose km running total a trip counts toward.
- `created_at`, `updated_at` (N)

Any member (owner or agent) of the finance instance can create/update/delete expenses; superusers
get no access. An archived project takes no new expenses, but one already on it stays editable.

---

### `{prefix}_email_suppression`

| Attribute | Type | Role                                                              |
| --------- | ---- | ----------------------------------------------------------------- |
| `id`      | S    | Hash key (PK) — the lowercased email address itself, not a nanoid |

No GSIs. Durable (deletion protection, 35-day PITR). Addresses Toolbox has stopped mailing because
SES reported a **permanent** bounce or a **spam complaint** for them (issue #6). Written by the
worker Lambda from the SES configuration set's `BOUNCE`/`COMPLAINT` event destination
(`infra/ses_feedback.tf` → `api/src/suppression.rs`); read with one `BatchGetItem` of the
recipients before every instance-mail send (ticket replies and notices, staff notifications,
invoices and credit notes), which then leaves a suppressed address out. Keyed on the address
rather than an id because that lookup is the only access pattern, and the reason it has to be a
strongly consistent key read rather than a GSI. Global, not per instance — see
`suppression.rs`'s doc comment. Rows are only ever removed by an operator (`cli suppression
remove`).

**Non-obvious attributes:**

- `reason` (S) — `hard_bounce` | `complaint`. Written with `if_not_exists`: the _first_ event
  wins, so a complaint stays a complaint after SES starts bouncing the address as
  `OnAccountSuppressionList`.
- `detail` (S) — absent when SES gave none; the first event's bounce sub-type, SMTP status and
  diagnostic code, or the complaint's feedback type. Capped at 500 chars. Also `if_not_exists`.
- `suppressed_at` (N) — first event (`if_not_exists`)
- `last_event_at` (N) — most recent event
- `event_count` (N) — `ADD`ed on every event, so a redelivered SNS message counts twice; it is
  for an operator's eye, not a precise tally

---

### `{prefix}_ephemeral_state`

| Attribute | Type | Role                                                                                                                    |
| --------- | ---- | ----------------------------------------------------------------------------------------------------------------------- |
| `id`      | S    | Hash key (PK) — a random nanoid for WebAuthn challenges; a deterministic, hash-derived string for the two `kind`s below |

No GSIs. Ephemeral: `ttl { attribute_name = "expires_at" }`, no deletion protection, no PITR.
Generic key/value store, namespaced by a `kind` discriminator that is deliberately _not_ a GSI
key — every access pattern here is a `GetItem` by `id` (the opaque token/challenge handed to the
client, or a value the caller can recompute), never a scan or query by kind. Backs:

- WebAuthn registration/login challenges (`kind: "reg"` / `"auth"`), `id` a random 32-char nanoid.
- The public submit form's 6-digit email-verification code (`kind: "submit_code"`). **Stored here,
  never in `login_code`** — see `auth::SUBMIT_CODE_STATE_KIND`'s doc comment and
  `tests/submit_code_dynamodb_local.rs` for why that separation is a security requirement (sharing
  storage with the user login-code flow would let a code minted for the public, unauthenticated
  submit form be presented to `verifyAuthCode`, or vice versa). `id` is deterministic —
  `sha256("submit_code_{sha256(instance_id:email)}")`-derived, via `auth::submit_code_state_id` —
  scoped to `(instance_id, email)` rather than `email` alone (unlike `login_code`'s hash key),
  since a requester may hold an outstanding code for more than one public instance at once; a
  second request for the same pair reuses this same slot, which is what makes the 30s resend rate
  limit a single-row read, mirroring `login_code`.
- The requester submit-token flow's short-lived, single-purpose capability token (`kind:
"submit_token"`), scoped to `{email, instance_id}` and only usable for `submitTicket`. `id` is
  likewise deterministic, derived from the token's own sha256 hash (folded into the row id rather
  than embedding a separate id in the token, since there is no listing access pattern to
  support).

**Non-obvious attributes:**

- `kind` (S) — discriminator; see above
- `payload` (S) — opaque JSON, meaning depends on `kind`
- `expires_at` (N) — drives TTL deletion

---

### `{prefix}_processed_message`

| Attribute        | Type | Role                                               |
| ---------------- | ---- | -------------------------------------------------- |
| `ses_message_id` | S    | Hash key (PK) — SES's own message id, not a nanoid |

No GSIs. Ephemeral: `ttl { attribute_name = "expires_at" }`, no deletion protection, no PITR.
Inbound-mail idempotency: one row per SES message id, written with a conditional `PutItem`
(`attribute_not_exists(ses_message_id)`) _before_ any other processing — a duplicate SQS
delivery of the same message finds the condition already failed and exits cleanly instead of
creating a second ticket or reply. See "Known issues and risks" below for the window this does
and does not close.

**Non-obvious attributes:**

- `processed_at` (N)
- `expires_at` (N) — drives TTL deletion; retained only long enough to outlast SQS's redelivery
  window (the queue's visibility timeout and its 3-retry DLQ policy), not indefinitely

---

## Known issues and risks

> Each entry below that is worth acting on has a GitHub issue: [#4](../../issues/4) message
> ordering within a second, [#9](../../issues/9) inbound mark-before-work, [#10](../../issues/10)
> slug uniqueness, [#12](../../issues/12) ticket-number gaps. This register is the technical
> detail; the issues are where the decision to act gets made. Keep them in step — an entry that
> gets fixed should be struck through here rather than deleted, so the record of what was once
> wrong survives.

This section covers correctness bugs, race conditions, and consistency gaps that follow from the
design above, called out ahead of the code that would trigger them landing (steps 5–7 of the
build plan). Update it as steps land, rather than leaving it purely speculative.

---

### Race conditions

#### `counter` — the per-instance ticket number must come from an atomic `ADD`, never read-then-write

The obvious-looking implementation — `GetItem` the counter row, add 1 in application code,
`PutItem` the result back — has an unavoidable race: two worker Lambda invocations
processing two new messages for the same instance at (nearly) the same time can both read
`next_ticket_number = 41`, both compute 42, and both write 42. The result is two tickets sharing
one `[#{slug}-42]` subject tag and one `instance_number` GSI value — which breaks
`instance_number-index` lookups (an exact-match query is supposed to resolve to _one_ ticket) and
produces a confusing subject collision for the two requesters involved.

The fix is what this table exists for: `UpdateItem` with `ADD next_ticket_number :one` and
`ReturnValues::UpdatedNew`, which DynamoDB executes as a single atomic read-modify-write
server-side — no two concurrent `ADD`s can observe the same "before" value. The counter table has
no other access pattern, so there is no legitimate reason for a resolver to `GetItem` it directly;
if one ever does, that is the bug to look for first.

#### `counter` — finalizing an invoice can leave a gap in the numbering, never a duplicate

`finalizeInvoice`'s algorithm allocates `last_invoice_number` (the same atomic `ADD`, same
gap-not-duplicate guarantee as `next_ticket_number` above) _before_ it knows whether the
conditional `UpdateItem` that actually finalizes the invoice will succeed. If that write's
condition fails — the draft's `version` no longer matches, because another edit or another
finalize attempt raced this one and won — the number that was just allocated is never written onto
any invoice: it is permanently skipped, and the caller sees `CONFLICT` ("invoice changed, reload").
An explicit `finalizeInvoice(number:)` has no such gap: its number isn't taken from the counter,
and the reservation row is written in the same transaction as the invoice, so a failed finalize
leaves that number free for a retry.
This is a deliberate trade, not a bug to fix: allocating the number only _after_ confirming the
write would succeed would need either a second round trip inside the same logical operation (its
own new race) or folding the counter `ADD` into the same transaction as the invoice write, and
`ADD`ing a shared per-instance counter inside a transaction would serialize every concurrent
finalize across the whole instance on that one row, for a purely cosmetic guarantee (a gap in
`008, 010, 011, …` costs nothing an accountant cares about; a duplicate `010, 010` would). Two
invoices sharing the same `number` is the failure mode this must prevent, and it does: the counter
never moves backward, a failed finalize never writes the number it allocated onto anything, and
every finalize's transaction creates that number's reservation row only if it doesn't already exist
— which is what also covers a number an owner chose explicitly.

#### `processed_message` — the idempotency check has a window, not a guarantee, against non-SQS redelivery

The conditional `PutItem` (`attribute_not_exists(ses_message_id)`) closes the specific race SQS
redelivery creates: two overlapping Lambda invocations for the same `ses_message_id` (an
at-least-once queue redelivering before the first invocation finishes, or two invocations from a
raised `batch_size`) will have exactly one `PutItem` succeed, and the loser exits without touching
`ticket`/`ticket_message`. That is a real, load-bearing guarantee, not a false one.

What it does _not_ guard against: the row is written before step 6 ("Store") completes, so a
Lambda that crashes (times out, OOMs, is killed) _after_ the `PutItem` succeeds but _before_ the
`ticket_message` is stored will leave `processed_message` marked as processed for a message that
was, from the requester's point of view, silently dropped. SQS's retry will not help — the
idempotency check itself will reject the retry. This is the inverse failure mode from the one the
table is designed to prevent, and is an inherent tension in "mark done first, then do the work":
marking done _after_ the work closes this gap but reopens the original race (a second delivery
arriving mid-processing would not yet see the row). A durable fix needs a two-phase state (e.g. a
`processing` marker with its own short TTL, promoted to permanent only after the ticket write
commits, with a periodic sweep re-driving anything stuck in `processing` past its TTL) — not
implemented as of this step; flagged here so step 7 (inbound mail) makes a deliberate choice
about it rather than inheriting the simple version by default.

#### Deleted instances — a former member with a ticket id already in hand can still reach it

`User.memberships` filtering out deleted instances (see the `deleted`
attribute's entry above) keeps a former member's instance switcher clean, but
it is a _listing_ filter, not an access-control check baked into every
resolver. `Query.ticket(id)`/`Ticket.messages` authorize by checking
`is_member(memberships, ticket.instance_id)` against the caller's _current_
membership list — and that list is computed fresh, from `membership`, on
every request (`auth::fetch_update_user_auth_info`), independent of whether
the instance itself is deleted. So a member of a deleted instance who already
has one of its ticket ids (from an old email thread, a bookmarked link, browser
history) can still open that specific ticket: membership isn't revoked by
deleting the instance, only the instance's own visibility is hidden.

This is deliberate, not an oversight: closing it would mean either stripping
every deleted instance's memberships from `AuthInfo::User` on every request
(a DB read added to the hot path of every authenticated GraphQL call, for a
narrow edge case) or filtering `AuthInfo::User.memberships` at auth time by a
per-instance `deleted` lookup (same cost, same hot path). Both were rejected
for the same reason `access_time`'s throttling exists: `auth::fetch_update_user_auth_info`
runs on every authenticated request, and adding an unconditional extra read
there for a narrow edge case is the wrong trade. If this needs closing later,
the fix is scoped to `Query.ticket`/`Ticket.messages`/`Ticket.*` resolvers
(check the ticket's own instance's `deleted` there, where a read already
happens), not to the auth hot path.

#### `instance.slug` — uniqueness is a pre-check, not a guarantee, against a concurrent pair of creates

DynamoDB only enforces uniqueness on a table's primary key, and `instance`'s primary key is a
random nanoid `id`, not `slug` — so nothing at the database level stops two `PutItem`s from
succeeding with the same `slug`. Two options were on the table:

1. **A deterministic id derived from the slug** (e.g. `id = hash(slug)`), so a conditional
   `PutItem` (`attribute_not_exists(id)`) on the primary key itself enforces uniqueness for real.
   Rejected: `id` is the stable foreign key every other table references (`inbound_address`,
   `membership`, and eventually `ticket`), and slugs are expected to be editable (`instance
update`/a future settings-page rename). A scheme that ties `id` to the _current_ slug breaks the
   moment a slug is renamed — either the id would have to change too (impossible; everything else
   already points at the old one) or the id/slug relationship silently stops being enforced after
   the first rename, which is worse than not enforcing it at all.
2. **An explicit pre-check plus a documented race**: `create_instance`'s callers (`bin/cli.rs`'s
   `instance create`, and, once instance creation is exposed there, the GraphQL layer) call
   `get_instance_id_by_slug` first and reject a taken slug before writing. `db::Handler::create_instance`
   itself does not re-check — a `PutItem` with `condition_expression("attribute_not_exists(id)")`
   only guards against an astronomically unlikely nanoid collision, not a slug collision.

**Chosen: option 2.** The race this leaves open — two concurrent callers that both pass the
pre-check for the same slug, so both writes succeed and two instances end up sharing one slug — is
real but narrow: instance creation is an operator/admin-driven, low-frequency bootstrap action —
`instance create` in the CLI, and, since the superuser feature landed, the equivalent
`createInstance` GraphQL mutation (superuser-only, per `CLAUDE.md`'s superuser boundary) — not a
high-concurrency user-facing path, so the pre-check-then-write window is milliseconds wide and
would require two operators (or one operator and one superuser, racing each other across the CLI
and the web admin UI) creating the exact same organisation at the exact same moment. If it ever
happens, `get_instance_id_by_slug` (`slug-index`, collapsed through `at_most_one`) will start
returning a data-integrity error on the next read — loud, not silent — because the index would
then have two rows for one slug value. The fix at that point is a manual `instance update` to
rename one of the two colliding instances' slugs — CLI-only: `updateInstance` deliberately has no
`slug` argument (slugs are immutable over GraphQL; see that mutation's doc comment) — no automatic
detection or recovery is implemented.

#### `ticket` marker attributes — a crash between two GSI-affecting updates leaves an inconsistent listing state

Setting `instance_status`, `instance_visible` and `instance_assignee` correctly together (e.g. on
delete: flip `instance_status` to `…#deleted`, `REMOVE instance_visible`, `REMOVE
instance_assignee`) needs to happen in a single `UpdateItem` call so it is atomic from any
reader's point of view — DynamoDB does not offer a multi-attribute "all or nothing across two
calls" primitive short of a transaction. As long as every write path that touches more than one
of these three attributes does so in one `UpdateItem`, this is not a real gap (DynamoDB guarantees
atomicity within a single item's `UpdateItem`). It is called out here as a _discipline_ risk
rather than a DynamoDB limitation: a future write path that updates `instance_status` in one call
and `instance_visible` in a second, for expedience, would reintroduce exactly this race under a
crash between the two calls. Code review on any new ticket-mutating resolver should check this.

---

### Message thread ordering within one second

`ticket_message.created_at` is in whole seconds, and it is the sort key of
`ticket_id-created_at-index`. Two messages written in the same second — an inbound message and
the notification it triggers is the normal case — therefore tie on the sort key, and DynamoDB may
return tied rows in either order.

`list_ticket_messages` breaks the tie on `id`, so a thread's order is **stable**: a reader never
sees the same thread reshuffle between reads. But `id` is a random nanoid, so within a single
second the order is arbitrary rather than true insertion order. Two agent replies seconds apart
are unaffected; a reply and its automatic notification could display in either order.

**Fix**, when it matters: give `ticket_message` a millisecond-granular sort key (a new attribute,
since `created_at` is second-granular across every other table and is exposed as `createdAt: Int!`
in seconds), or make message ids time-sortable (ULID/KSUID) so the `id` tiebreak _is_ insertion
order. Both are schema changes and neither is worth doing before there is a reason.

### GSI eventual consistency

All GSI-based lookups use DynamoDB's default eventually-consistent reads; strong consistency is
not available on GSIs. This is expected to affect, once the relevant steps land:

- **`instance.slug-index`** — an instance created and immediately visited at `/app/:slug` (e.g.
  scripted setup) could momentarily 404.
- **`user.email-index`** — a user created and immediately signing in could momentarily fail to
  resolve. Low risk in practice since account creation and first login are rarely within
  milliseconds of each other.
- **`ticket.instance_number-index`** — a ticket created moments before an inbound reply with a
  matching subject tag arrives could fall through subject-tag resolution to "no match", opening a
  new ticket instead of appending to the existing one. The fallback (new ticket) is not silently
  wrong — the reply is stored, just under the wrong ticket — but it produces a visible duplicate.
- **`ticket_message.rfc_message_id-index`** — the same failure mode as above, for `In-Reply-To`/
  `References` threading of a fast follow-up reply.
- **`invoice.project_id-list_key-index`** — `updateProject` finds the drafts to re-stamp with a
  new brand through this index, so a draft created in the same instant as the brand change (or by a
  `createInvoice` that read the project just before it) can keep the old `brand_id`. Only the
  `invoices(brandId:)` filter is affected — the draft still _shows_ its project's brand, and
  finalization stamps the right one — and the next brand change, or finalizing, corrects it.

Primary-table reads (`GetItem`, `BatchGetItem`) use strongly consistent reads by default, so
entity fetches by id are reliable; only the GSI-mediated resolution steps above carry this risk.
