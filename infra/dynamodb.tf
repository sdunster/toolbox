# DynamoDB tables for Toolbox.
#
# This file is the source of truth for the schema — `api/src/bin/local-tables.rs`
# is transcribed from it by hand (DynamoDB Local has no Terraform provider) and
# must be kept in sync whenever a table or GSI is added here; `make
# local-tables-check` in CI is the tripwire that catches drift. See SCHEMA.md for
# the full attribute-by-attribute documentation.
#
# Conventions:
#   - Table name is "${var.db_prefix}_<entity>"; GSI name is "<hashkey>-index" or
#     "<hashkey>-<sortkey>-index".
#   - PAY_PER_REQUEST billing throughout — no provisioned throughput to tune.
#   - Durable tables get deletion_protection_enabled + 35-day point-in-time
#     recovery. The three ephemeral tables (login_code, ephemeral_state,
#     processed_message) get native TTL instead, and no deletion protection —
#     their rows are, by design, worthless once expired.
#   - Only key and GSI-key attributes are declared below. DynamoDB requires an
#     `attribute` block for every attribute used as a table or index key, and
#     forbids one for anything else — the remaining fields on each item are
#     schema-free and documented in SCHEMA.md instead.
#
# This project is prod-only (see CLAUDE.md / the build plan), so there is no
# parallel test-prefix table set the way seslogin has one.

# ── instance ───────────────────────────────────────────────────────────────────

resource "aws_dynamodb_table" "instance" {
  name                        = "${var.db_prefix}_instance"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "slug"
    type = "S"
  }

  # Resolves a human-readable slug (from a URL: /app/:slug, /submit/:slug) to an
  # instance id. KEYS_ONLY: the caller always follows up with a GetItem for the
  # full instance record, so projecting more here would just be wasted storage.
  global_secondary_index {
    name = "slug-index"
    key_schema {
      attribute_name = "slug"
      key_type       = "HASH"
    }
    projection_type = "KEYS_ONLY"
  }
}

# ── inbound_address ──────────────────────────────────────────────────────────

resource "aws_dynamodb_table" "inbound_address" {
  name                        = "${var.db_prefix}_inbound_address"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "address"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  # Hash key is the lowercased full address ("support@example.com") or a
  # wildcard ("*@sub.example.com"), not an opaque id — inbound-mail routing
  # (api/src/inbound/routing.rs, a later step) does GetItem-by-address directly,
  # first for the exact address and then for the "*@domain" fallback.
  attribute {
    name = "address"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # Instance settings page: list every inbound address (and its kind) owned by
  # an instance. ALL: the settings UI renders address/kind/created_at directly
  # from the list, and there are at most a handful of addresses per instance, so
  # the per-item storage cost of projecting everything is negligible next to
  # avoiding an N-way BatchGetItem.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── user ──────────────────────────────────────────────────────────────────────

resource "aws_dynamodb_table" "user" {
  name                        = "${var.db_prefix}_user"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "email"
    type = "S"
  }

  # Email-code login (requestAuthCode/verifyAuthCode): resolve email -> user id
  # without reading the full item. KEYS_ONLY for the same reason as
  # instance.slug-index — the login path only needs the id to drive the next
  # GetItem.
  global_secondary_index {
    name = "email-index"
    key_schema {
      attribute_name = "email"
      key_type       = "HASH"
    }
    projection_type = "KEYS_ONLY"
  }
}

# ── membership ────────────────────────────────────────────────────────────────

resource "aws_dynamodb_table" "membership" {
  name                        = "${var.db_prefix}_membership"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "user_id"
    type = "S"
  }

  # Instance settings page: list every member (and their role) of an instance.
  # ALL avoids an N-way BatchGetItem to render the member list.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
  # "me" query / instance switcher: list every instance a user belongs to, with
  # their role in each. ALL for the same reason as instance_id-index above — a
  # user typically belongs to a handful of instances at most.
  global_secondary_index {
    name = "user_id-index"
    key_schema {
      attribute_name = "user_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── ticket ────────────────────────────────────────────────────────────────────
#
# instance_status, instance_visible and instance_assignee are the sparse-GSI
# trick that drives every ticket list page. They are composite marker
# attributes — not independent fields — and per the house rule (CLAUDE.md:
# "omit optional attributes, never write Null") they are written only when
# applicable and REMOVEd, never set to AttributeValue::Null, when they stop
# applying. DynamoDB only indexes items where a GSI's hash key attribute is
# present, so REMOVEing the attribute is what drops a ticket out of a list —
# writing Null would leave the item indexed with a null sort position instead.
resource "aws_dynamodb_table" "ticket" {
  name                        = "${var.db_prefix}_ticket"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  # "{instance_id}#open" | "{instance_id}#closed" | "{instance_id}#deleted".
  # Always present (every ticket has a status), so this GSI is not sparse in
  # the "attribute sometimes absent" sense — it is sparse in the sense that
  # each value only ever matches one status at a time.
  attribute {
    name = "instance_status"
    type = "S"
  }
  # "{instance_id}", present only when status != deleted. Sparse: sort order
  # for the All page, with deleted tickets dropped out entirely.
  attribute {
    name = "instance_visible"
    type = "S"
  }
  # "{instance_id}#{assignee_user_id}", present only when assigned and visible.
  # Sparse: the "assigned to me" filter.
  attribute {
    name = "instance_assignee"
    type = "S"
  }
  attribute {
    name = "last_activity_at"
    type = "N"
  }
  # "{instance_id}#{number}", always present — used to resolve the
  # "[#{slug}-{number}]" subject tag (after slug -> instance_id) back to a
  # ticket during inbound-mail threading.
  attribute {
    name = "instance_number"
    type = "S"
  }

  # Open/Closed list pages, split by status, newest activity first.
  global_secondary_index {
    name = "instance_status-last_activity_at-index"
    key_schema {
      attribute_name = "instance_status"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "last_activity_at"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
  # All list page (every non-deleted ticket for the instance).
  global_secondary_index {
    name = "instance_visible-last_activity_at-index"
    key_schema {
      attribute_name = "instance_visible"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "last_activity_at"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
  # "Assigned to me" filter.
  global_secondary_index {
    name = "instance_assignee-last_activity_at-index"
    key_schema {
      attribute_name = "instance_assignee"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "last_activity_at"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
  # ALL projection on the three listing GSIs above: every ticket list page in
  # the web UI renders subject/status/requester/assignee/last_activity_at
  # straight from the list response — projecting everything avoids a
  # per-row GetItem for what is, by construction, the common case (paging
  # through a queue).
  #
  # Subject-tag resolution during inbound-mail threading: exact lookup of a
  # ticket by its per-instance number. KEYS_ONLY — the caller does a follow-up
  # GetItem on the resolved id anyway, to get a strongly consistent read
  # before appending a message and bumping last_activity_at.
  global_secondary_index {
    name = "instance_number-index"
    key_schema {
      attribute_name = "instance_number"
      key_type       = "HASH"
    }
    projection_type = "KEYS_ONLY"
  }
}

# ── ticket_message ───────────────────────────────────────────────────────────

resource "aws_dynamodb_table" "ticket_message" {
  name                        = "${var.db_prefix}_ticket_message"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "ticket_id"
    type = "S"
  }
  attribute {
    name = "created_at"
    type = "N"
  }
  attribute {
    name = "rfc_message_id"
    type = "S"
  }

  # Thread view: every message for a ticket, in order. ALL — the thread view
  # renders body_text/body_html/attachments directly from the list, and a
  # ticket's message count is small enough that projecting everything beats an
  # N-way GetItem per page render.
  global_secondary_index {
    name = "ticket_id-created_at-index"
    key_schema {
      attribute_name = "ticket_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "created_at"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
  # Inbound-mail threading: resolve an In-Reply-To/References header back to
  # the ticket_message (and thus ticket_id) it answers. KEYS_ONLY — this is an
  # id resolution step; the caller reads the resolved ticket_message (and its
  # parent ticket) with a separate strongly consistent GetItem.
  global_secondary_index {
    name = "rfc_message_id-index"
    key_schema {
      attribute_name = "rfc_message_id"
      key_type       = "HASH"
    }
    projection_type = "KEYS_ONLY"
  }
}

# ── counter ───────────────────────────────────────────────────────────────────
# Atomic ADD counter, one row per instance (hash key = instance id), backing
# per-instance sequential ticket numbers. See SCHEMA.md "Known issues and
# risks" for the read-then-write race this table's *misuse* would create —
# the number must come from an atomic UpdateItem ADD, never a read-modify-write.
# Also holds one `{instance_id}#invoice#{number}` reservation row per finalized
# invoice, created in the finalize transaction — see SCHEMA.md.

resource "aws_dynamodb_table" "counter" {
  name                        = "${var.db_prefix}_counter"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
}

# ── login_code ────────────────────────────────────────────────────────────────

resource "aws_dynamodb_table" "login_code" {
  name         = "${var.db_prefix}_login_code"
  billing_mode = "PAY_PER_REQUEST"
  hash_key     = "email"

  attribute {
    name = "email"
    type = "S"
  }

  ttl {
    attribute_name = "expires_at"
    enabled        = true
  }
}

# ── user_token ────────────────────────────────────────────────────────────────

resource "aws_dynamodb_table" "user_token" {
  name                        = "${var.db_prefix}_user_token"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }

  # No token_hash GSI: an mtu_{id}.{secret} token carries its own row id, so
  # verification is a strongly consistent GetItem on id (same shape as
  # api_token below).
}

# ── oauth_grant ───────────────────────────────────────────────────────────────
# One row per OAuth client a user has authorized (the MCP interface): the
# current access + refresh token hashes and the grant's audience. Durable table
# (deletion protection + PITR) whose rows also carry a native TTL on
# expires_at — the grant's absolute 90-day cap — so a grant that outlives it
# is reaped without a sweeper. Expiry is *also* checked in the application,
# since TTL deletion can lag by up to 48h. See SCHEMA.md.

resource "aws_dynamodb_table" "oauth_grant" {
  name                        = "${var.db_prefix}_oauth_grant"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "user_id"
    type = "S"
  }

  # Backs the "connected apps" list (a user's own grants). ALL: low-cardinality
  # and every field is rendered directly from the list.
  global_secondary_index {
    name = "user_id-index"
    key_schema {
      attribute_name = "user_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }

  ttl {
    attribute_name = "expires_at"
    enabled        = true
  }
}

# ── api_token ─────────────────────────────────────────────────────────────────
# Instance-scoped integration credentials (mta_{id}.{secret}) authorising
# submitVerifiedTicket. No token_hash GSI, same as user_token
# above — see SCHEMA.md for why: the token carries its own row id, so
# verification is a GetItem by id, never a GSI lookup with an eventual-
# consistency window.

resource "aws_dynamodb_table" "api_token" {
  name                        = "${var.db_prefix}_api_token"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # The token management page: list every token for an instance. ALL — same
  # reasoning as membership's instance_id-index: low-cardinality, low-traffic,
  # and every field is rendered directly from the list.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── client ───────────────────────────────────────────────────────────────────
# Who a finance instance bills: the bill-to name, ABN, address, email and
# payment terms every invoice of its projects prints (frozen into the
# invoice's snapshot at finalization). Finance-only, like project.

resource "aws_dynamodb_table" "client" {
  name                        = "${var.db_prefix}_client"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # The clients list: every client of one instance. ALL, unpaginated — the
  # same reasoning as project's instance_id-index.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── project ──────────────────────────────────────────────────────────────────
# A job a finance instance bills one client for — see CLAUDE.md's
# "Finance" house rule. Finance-only: every write path rejects a support
# instance.

resource "aws_dynamodb_table" "project" {
  name                        = "${var.db_prefix}_project"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # The projects list page: every project for one instance. ALL — same
  # reasoning as inbound_address/api_token's instance_id-index: low
  # cardinality (an instance's clients/jobs, not a user-generated table), and
  # every field is rendered directly from the list.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── billable_item ────────────────────────────────────────────────────────────
# One line of work recorded against a project, later collected onto an
# invoice — see CLAUDE.md's "Finance" house rule. `date` (YYYY-MM-DD) is
# the sort key of both listing GSIs, newest first; it is also a DynamoDB
# reserved word, so every expression that names it aliases it (`#d`).

resource "aws_dynamodb_table" "billable_item" {
  name                        = "${var.db_prefix}_billable_item"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "project_id"
    type = "S"
  }
  attribute {
    name = "date"
    type = "S"
  }

  # The instance-wide billable items page. ALL: every field is rendered in
  # the list, and the unbilled/billed filter (`invoice_id` presence) runs as
  # a FilterExpression over the projected rows.
  global_secondary_index {
    name = "instance_id-date-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "date"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

  # One project's items — the project page's list, and (next) the pool an
  # invoice is drawn from. ALL for the same reason.
  global_secondary_index {
    name = "project_id-date-index"
    key_schema {
      attribute_name = "project_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "date"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── expense ──────────────────────────────────────────────────────────────────
# Money a finance instance spent — a purchase, or a cents-per-km vehicle
# trip — optionally against one of its projects; see CLAUDE.md's "Expenses"
# house rule. Same key shape as billable_item: `date` (YYYY-MM-DD, a reserved
# word, aliased `#d`) sorts both listing GSIs, newest first.

resource "aws_dynamodb_table" "expense" {
  name                        = "${var.db_prefix}_expense"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "project_id"
    type = "S"
  }
  attribute {
    name = "date"
    type = "S"
  }

  # The instance-wide expenses page, and the per-person financial-year
  # vehicle km total (a `date BETWEEN` range on this index). ALL: every
  # field is rendered in the list, and the category filter runs as a
  # FilterExpression over the projected rows.
  global_secondary_index {
    name = "instance_id-date-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "date"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

  # One project's expenses. Sparse: `project_id` is optional and omitted
  # when unset, so an expense with no project never appears here.
  global_secondary_index {
    name = "project_id-date-index"
    key_schema {
      attribute_name = "project_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "date"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── invoice ──────────────────────────────────────────────────────────────────
# A project's billable items collected for billing — see CLAUDE.md's
# "Finance" house rule. `created_at` (N) is the sort key of both listing
# GSIs, newest first. `status`, `number`, and `version` are DynamoDB
# reserved words, so every expression that names one aliases it.
# Attach/detach/finalize use TransactWriteItems (Update/Put/Delete items
# only, no ConditionCheck) against this table and `billable_item` (finalize:
# `counter`) together;
# IAM authorises each item via the existing PutItem/UpdateItem/DeleteItem grants.

resource "aws_dynamodb_table" "invoice" {
  name                        = "${var.db_prefix}_invoice"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "project_id"
    type = "S"
  }
  attribute {
    name = "list_key"
    type = "S"
  }

  # The instance-wide invoices list, by `list_key` — `{issue_date}#{number}`
  # once finalized, `{created date}#draft#…` before — so it runs in issue-date
  # order however the invoices were entered. ALL: every field the list needs
  # (status, number, total, project) is projected, and the
  # DRAFT/UNPAID/PAID filter runs as a FilterExpression over the projected
  # rows.
  global_secondary_index {
    name = "instance_id-list_key-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "list_key"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

  # One project's invoices — the project page's list. ALL for the same
  # reason.
  global_secondary_index {
    name = "project_id-list_key-index"
    key_schema {
      attribute_name = "project_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "list_key"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

}

# ── credit_note ──────────────────────────────────────────────────────────────
# An adjustment/credit note against one finalized invoice — see CLAUDE.md's
# "Payments and credit notes" house rule. Issued in one TransactWriteItems with
# an Update on its invoice (Put/Update items only — the existing
# PutItem/UpdateItem grants cover it). Never updated afterwards except to
# cache its PDF key and record a send; never deleted. `number` and `snapshot`
# are reserved words, aliased in any expression that names them.

resource "aws_dynamodb_table" "credit_note" {
  name                        = "${var.db_prefix}_credit_note"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "invoice_id"
    type = "S"
  }
  attribute {
    name = "list_key"
    type = "S"
  }

  # The instance-wide list, and the GST report / CSV export (every credit
  # note in the instance), by `list_key` (`{issue_date}#{number}`). ALL:
  # every field is rendered or summed.
  global_secondary_index {
    name = "instance_id-list_key-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "list_key"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

  # One invoice's credit notes — the invoice page.
  global_secondary_index {
    name = "invoice_id-list_key-index"
    key_schema {
      attribute_name = "invoice_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "list_key"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

}

# ── message_delivery ─────────────────────────────────────────────────────────
# What SES reported for each recipient of each customer-facing ticket message
# (api/src/ticket_delivery.rs), written by the worker lambda from SES
# events. Keyed `{ses_message_id}#{email}` — the event names SES's message id
# and (by tag) the ticket, so the write is an upsert by primary key with no
# lookup. Status only moves forward (conditioned on `delivery_rank`). Plus one
# row per message, keyed by the bare `{ses_message_id}`, holding the first
# open/click time (opens and clicks can't be told apart per recipient).

resource "aws_dynamodb_table" "message_delivery" {
  name                        = "${var.db_prefix}_message_delivery"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "ticket_id"
    type = "S"
  }

  # A ticket's thread view: every delivery row for the ticket, in one query.
  # ALL: every field is rendered.
  global_secondary_index {
    name = "ticket_id-index"
    key_schema {
      attribute_name = "ticket_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── broadcast ────────────────────────────────────────────────────────────────
# One announcement email sent from a support instance to a list of addresses —
# see CLAUDE.md's "Broadcasts" entry. `recipients` is a list of maps updated in
# place by index — each send's result, and each SES delivery event, by the
# worker lambda (api/src/broadcast_send.rs, api/src/broadcast_events.rs).
# `send_seq`/`next_batch_at` track the paced batch chain. Never deleted.

resource "aws_dynamodb_table" "broadcast" {
  name                        = "${var.db_prefix}_broadcast"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "created_at"
    type = "N"
  }

  # An instance's broadcast history, newest first. ALL: the page renders
  # every field, including each recipient's status.
  global_secondary_index {
    name = "instance_id-created_at-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "created_at"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── webauthn_credential ──────────────────────────────────────────────────────

resource "aws_dynamodb_table" "webauthn_credential" {
  name                        = "${var.db_prefix}_webauthn_credential"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "user_id"
    type = "S"
  }

  # Passkey login (discoverable-credential flow) and the settings page's
  # passkey list/the 10-passkeys-per-user cap. ALL: both call sites need the
  # full serialized credential, not just its id.
  global_secondary_index {
    name = "user_id-index"
    key_schema {
      attribute_name = "user_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── ephemeral_state ──────────────────────────────────────────────────────────
# Generic ephemeral key/value store with native TTL, namespaced by a `kind`
# discriminator (not a GSI key — see SCHEMA.md). Backs WebAuthn
# registration/login challenges and the requester submit-token flow.

resource "aws_dynamodb_table" "ephemeral_state" {
  name         = "${var.db_prefix}_ephemeral_state"
  billing_mode = "PAY_PER_REQUEST"
  hash_key     = "id"

  attribute {
    name = "id"
    type = "S"
  }

  ttl {
    attribute_name = "expires_at"
    enabled        = true
  }
}

# ── email_suppression ────────────────────────────────────────────────────────
# Addresses Toolbox stops mailing after SES reports a hard bounce or a spam
# complaint (api/src/suppression.rs, written by the worker Lambda from
# the configuration set's feedback events — ses_feedback.tf). Hash key `id` is
# the lowercased address itself, so a send checks its recipients with one
# BatchGetItem. Durable: an address stays suppressed until an operator removes
# it (`cli suppression remove`).

resource "aws_dynamodb_table" "email_suppression" {
  name                        = "${var.db_prefix}_email_suppression"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
}

# ── processed_message ────────────────────────────────────────────────────────
# Inbound-mail idempotency: one row per SES message id, written with a
# conditional PutItem (attribute_not_exists(ses_message_id)) before any other
# processing happens, so a duplicate SQS delivery of the same message exits
# cleanly instead of creating a second ticket/reply. See SCHEMA.md "Known
# issues and risks" for the window this does and does not close.

resource "aws_dynamodb_table" "processed_message" {
  name         = "${var.db_prefix}_processed_message"
  billing_mode = "PAY_PER_REQUEST"
  hash_key     = "ses_message_id"

  attribute {
    name = "ses_message_id"
    type = "S"
  }

  ttl {
    attribute_name = "expires_at"
    enabled        = true
  }
}

# ── household_person / household_account ─────────────────────────────────────
# Household instances (a family's personal finances) — see CLAUDE.md's
# "Household" entry. Household-only: every write path rejects another kind.

resource "aws_dynamodb_table" "household_person" {
  name                        = "${var.db_prefix}_household_person"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # Every person of one instance. ALL, unpaginated — a family has a handful.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

resource "aws_dynamodb_table" "household_account" {
  name                        = "${var.db_prefix}_household_account"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # Every account of one instance. ALL, unpaginated — a family has a handful.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── household_fx_rate ────────────────────────────────────────────────────────
# Historical daily exchange rates per household instance, loaded from the RBA's
# table F11.1 — see CLAUDE.md's "Household" entry. `id` is
# `{instance_id}#{pair}#{date}`, so a re-import overwrites.

resource "aws_dynamodb_table" "household_fx_rate" {
  name                        = "${var.db_prefix}_household_fx_rate"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "series"
    type = "S"
  }
  attribute {
    name = "date"
    type = "S"
  }

  # One pair's rates for one instance (`{instance_id}#{pair}`), by date: the
  # on-or-before lookup and range listings.
  global_secondary_index {
    name = "series-date-index"
    key_schema {
      attribute_name = "series"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "date"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── household_import_batch ────────────────────────────────────────────────────
# One bank export imported into one household account: its range, balances,
# what it left out and how it reconciled — see CLAUDE.md's "Household" entry.
resource "aws_dynamodb_table" "household_import_batch" {
  name                        = "${var.db_prefix}_household_import_batch"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "created_at"
    type = "N"
  }

  # An instance's imports, newest first.
  global_secondary_index {
    name = "instance_id-created_at-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "created_at"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── household_raw_row ─────────────────────────────────────────────────────────
# Every data row of an imported file, verbatim (`{batch_id}#{line_no}`).
# Never edited: the evidence behind each transaction.
resource "aws_dynamodb_table" "household_raw_row" {
  name                        = "${var.db_prefix}_household_raw_row"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "batch_id"
    type = "S"
  }
  attribute {
    name = "line_no"
    type = "N"
  }

  # A batch's rows in file order.
  global_secondary_index {
    name = "batch_id-line_no-index"
    key_schema {
      attribute_name = "batch_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "line_no"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── household_txn ─────────────────────────────────────────────────────────────
# Canonical, deduplicated household transactions — facts from the bank's
# export. `posted_key` is `{posted_date}#{seq}`.
resource "aws_dynamodb_table" "household_txn" {
  name                        = "${var.db_prefix}_household_txn"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "account_id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "posted_key"
    type = "S"
  }
  attribute {
    name = "spread_end"
    type = "S"
  }
  attribute {
    name = "provisional_key"
    type = "S"
  }

  # One account's transactions by date (listings, reconciliation neighbours).
  global_secondary_index {
    name = "account_id-posted_key-index"
    key_schema {
      attribute_name = "account_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "posted_key"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

  # Every account's transactions by date.
  global_secondary_index {
    name = "instance_id-posted_key-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "posted_key"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

  # Sparse: only transactions with a spread (a payment counted over the days
  # it covers) carry `spread_end`, the last of those days. A report reads the
  # ones reaching into its period, wherever they were posted.
  global_secondary_index {
    name = "instance_id-spread_end-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "spread_end"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }

  # Sparse: only an open provisional transaction (entered from a receipt, not
  # yet matched to its bank transaction or voided) carries `provisional_key`,
  # its `posted_key`. Such a row has `expected_account_id`, not `account_id`,
  # so it is in no account's index above.
  global_secondary_index {
    name = "instance_id-provisional_key-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "provisional_key"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── household_import_key ──────────────────────────────────────────────────────
# Uniqueness reservations for imports, written in the same transaction as
# what they reserve: `{account_id}#file#{sha256}` → batch, and
# `{account_id}#fp#{fingerprint}#{occurrence}` → transaction.
resource "aws_dynamodb_table" "household_import_key" {
  name                        = "${var.db_prefix}_household_import_key"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
}

# ── household_conflict ───────────────────────────────────────────────────────
# What a statement import couldn't settle on its own (a day the file and the
# stored transactions disagree, a balance that doesn't line up) until a member
# resolves it. `id` is `{batch_id}#{date}` or `{batch_id}#balance`.

resource "aws_dynamodb_table" "household_conflict" {
  name                        = "${var.db_prefix}_household_conflict"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "created_at"
    type = "N"
  }

  # An instance's conflicts, newest first.
  global_secondary_index {
    name = "instance_id-created_at-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "created_at"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── household_balance_check ──────────────────────────────────────────────────
# A closing balance someone read off a statement for one account on one day.
# `id` is `{account_id}#{date}`, so recording a day again replaces it. Whether
# it agrees with the transactions is derived on read, never stored.

resource "aws_dynamodb_table" "household_balance_check" {
  name                        = "${var.db_prefix}_household_balance_check"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "date"
    type = "S"
  }

  # An instance's balance checks, oldest date first.
  global_secondary_index {
    name = "instance_id-date-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "date"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── household_holding ────────────────────────────────────────────────────────
# One security held by one person or jointly, with its whole history (buys,
# sales, splits, residency changes, dividends) as one JSON attribute. Units,
# cost base and gains are derived on read, never stored.

resource "aws_dynamodb_table" "household_holding" {
  name                        = "${var.db_prefix}_household_holding"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── household_receipt / household_receipt_item ───────────────────────────────
# The evidence for a household transaction: a file in the mail bucket under
# `household-receipts/`, what it says, and the lines on it. A receipt moves
# with its transaction (`txn_id`) when a provisional one is matched to its
# bank transaction; nothing is deleted (`removed_at`).

resource "aws_dynamodb_table" "household_receipt" {
  name                        = "${var.db_prefix}_household_receipt"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "txn_id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # One transaction's receipts. ALL, unpaginated (at most 10 live ones).
  global_secondary_index {
    name = "txn_id-index"
    key_schema {
      attribute_name = "txn_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }

  # Every receipt of a household, for marking which of its transactions
  # have one (`householdReceiptCounts`). Removed ones are filtered by the
  # reader.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# One line of a receipt: `id` is `{receipt_id}#{line}`, so a receipt's list is
# read by key and replaced whole. `date_key` is `{date}#{id}`.
resource "aws_dynamodb_table" "household_receipt_item" {
  name                        = "${var.db_prefix}_household_receipt_item"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }
  attribute {
    name = "date_key"
    type = "S"
  }

  # An instance's receipt lines by date: a search by name reads a date range
  # and filters on `name_norm`.
  global_secondary_index {
    name = "instance_id-date_key-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "date_key"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── household_merchant ───────────────────────────────────────────────────────
# Who a household's transactions were with, under one name however the bank
# words it. A transaction's enrichment refers to one by id.

resource "aws_dynamodb_table" "household_merchant" {
  name                        = "${var.db_prefix}_household_merchant"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # Every merchant of one instance. ALL, unpaginated.
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}

# ── household_enrichment_event ───────────────────────────────────────────────
# Append-only history of every change to a transaction's enrichment, written
# in the same transaction as the change.

resource "aws_dynamodb_table" "household_enrichment_event" {
  name                        = "${var.db_prefix}_household_enrichment_event"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "txn_id"
    type = "S"
  }
  attribute {
    name = "created_at"
    type = "N"
  }

  # One transaction's history, newest first.
  global_secondary_index {
    name = "txn_id-created_at-index"
    key_schema {
      attribute_name = "txn_id"
      key_type       = "HASH"
    }
    key_schema {
      attribute_name = "created_at"
      key_type       = "RANGE"
    }
    projection_type = "ALL"
  }
}

# ── household_rule ───────────────────────────────────────────────────────────
# "Transactions like this mean that": a matcher and the enrichment values it
# sets, applied by code at import and on demand.

resource "aws_dynamodb_table" "household_rule" {
  name                        = "${var.db_prefix}_household_rule"
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "id"
  deletion_protection_enabled = true

  point_in_time_recovery {
    enabled                 = true
    recovery_period_in_days = 35
  }

  attribute {
    name = "id"
    type = "S"
  }
  attribute {
    name = "instance_id"
    type = "S"
  }

  # Every rule of one instance. ALL, unpaginated (at most 500).
  global_secondary_index {
    name = "instance_id-index"
    key_schema {
      attribute_name = "instance_id"
      key_type       = "HASH"
    }
    projection_type = "ALL"
  }
}
