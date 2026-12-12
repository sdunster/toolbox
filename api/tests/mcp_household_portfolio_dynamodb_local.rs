//! Integration tests for a household's investments against **DynamoDB
//! Local**, through the real schema and `mcp::handle_post`:
//!
//!   - a history recorded in one call, its cost base, parcels and return,
//!     then corrected, with the later figures following;
//!   - a joint holding and one owner's residency change, in the tax year;
//!   - what can't add up, a repeated call and a stale write change nothing;
//!   - another household's people and holdings, a superuser, a finance
//!     instance and a read-only connection.
//!
//! # Running this test
//!
//! ```sh
//! make local-up && make local-tables
//! cd api && set -a && . ../local/local.env && set +a
//! cargo test --test mcp_household_portfolio_dynamodb_local
//! ```
//!
//! Every test **skips itself** when no reachable local DynamoDB is configured.

mod common;

use common::mcp::*;
use serde_json::{Value, json};
use toolbox::db::{self, Handler as _};

struct World {
    f: Fixture,
    instance: String,
    finance_instance: String,
    token: String,
    read_only: String,
    outsider: String,
    sam: String,
    rae: String,
}

async fn world() -> Option<World> {
    let prefix = local_db_prefix().await?;
    let f = fixture(&prefix).await;
    let (instance, _) = make_instance(&f, "mcp-pf", db::InstanceKind::Household).await;
    let (finance_instance, _) = make_instance(&f, "mcp-pf-fin", db::InstanceKind::Finance).await;
    let agent = make_user(&f, "mcp-pf-agent", false).await;
    let superuser = make_user(&f, "mcp-pf-super", true).await;
    add_member(&f, &agent, &instance, false).await;
    add_member(&f, &agent, &finance_instance, true).await;
    let mut people = Vec::new();
    for name in ["Sam", "Rae"] {
        people.push(
            f.db()
                .create_household_person(
                    &instance,
                    &db::HouseholdPersonFields {
                        name: name.into(),
                        kind: db::HouseholdPersonKind::Adult,
                    },
                )
                .await
                .unwrap()
                .id,
        );
    }
    let rae = people.pop()?;
    let sam = people.pop()?;
    Some(World {
        token: access_token_for(&f, &agent).await,
        read_only: limited_access_token_for(&f, &agent, None, true).await,
        outsider: access_token_for(&f, &superuser).await,
        f,
        instance,
        finance_instance,
        sam,
        rae,
    })
}

impl World {
    async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
        call_tool(&self.f, &self.token, tool, args).await
    }

    async fn holding(&self, symbol: &str, currency: &str, owners: &[&str]) -> String {
        self.call(
            "create_household_holding",
            json!({ "instanceId": self.instance, "symbol": symbol, "name": symbol,
                    "currency": currency, "ownerPersonIds": owners }),
        )
        .await
        .unwrap()["holding"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn add(&self, events: Value) -> Result<Value, String> {
        self.call(
            "add_household_holding_events",
            json!({ "instanceId": self.instance, "events": events }),
        )
        .await
    }

    async fn get(&self, id: &str) -> Value {
        self.call("get_household_holding", json!({ "holdingId": id }))
            .await
            .unwrap()["holding"]
            .clone()
    }
}

#[tokio::test]
async fn a_history_is_recorded_priced_and_corrected() {
    let Some(w) = world().await else { return };
    let h = w.holding("vas.ax", "AUD", &[&w.sam]).await;
    let added = w
        .add(json!([
            { "holdingId": h, "kind": "BUY", "date": "2023-01-10", "units": "100",
              "unitPrice": "80", "feesCents": 1000 },
            { "holdingId": h, "kind": "SPLIT", "date": "2024-03-01", "newUnits": 2, "oldUnits": 1 },
            { "holdingId": h, "kind": "SELL", "date": "2024-06-03", "units": "50",
              "unitPrice": "50", "feesCents": 1000 },
            { "holdingId": h, "kind": "DIVIDEND", "date": "2024-04-18", "amountCents": 7000,
              "frankedCents": 7000, "frankingCreditCents": 3000 },
        ]))
        .await
        .unwrap();
    let summary = &added["holdings"][0];
    assert_eq!(summary["units"], "150");
    assert_eq!(summary["symbol"], "VAS.AX");
    assert_eq!(summary["figures"]["costBaseCents"], 600_750);
    assert_eq!(summary["figures"]["marketValueCents"], Value::Null);
    assert!(summary.get("parcels").is_none(), "a write answers briefly");

    let priced = w
        .call(
            "set_household_prices",
            json!({ "instanceId": w.instance,
                    "prices": [{ "symbol": "VAS.AX", "date": "2024-07-01", "unitPrice": "52.5" }] }),
        )
        .await
        .unwrap();
    let figures = &priced["holdings"][0]["figures"];
    assert_eq!(figures["marketValueCents"], 787_500);
    assert_eq!(figures["unrealisedCents"], 186_750);
    // 2,500 - 10 in, 2,002.50 of cost out.
    assert_eq!(figures["realisedCents"], 48_750);
    assert_eq!(figures["incomeCents"], 7_000);
    assert_eq!(figures["totalReturnCents"], 242_500);
    assert_eq!(figures["totalReturnBps"], 3_027);

    // The purchase really cost more: everything after it follows.
    let full = w.get(&h).await;
    assert_eq!(full["events"][0]["kind"], "BUY");
    assert_eq!(full["parcels"][0]["owners"][0]["acquired"], "2023-01-10");
    let buy = full["events"][0]["id"].as_str().unwrap();
    let fixed = w
        .call(
            "update_household_holding_event",
            json!({ "holdingId": h, "eventId": buy, "kind": "BUY", "date": "2023-01-10",
                    "units": "100", "amountCents": 1_000_000 }),
        )
        .await
        .unwrap();
    assert_eq!(fixed["holding"]["figures"]["costBaseCents"], 750_000);

    // The sale needs the purchase, so it can't go; nor can the holding.
    let err = w
        .call(
            "remove_household_holding_event",
            json!({ "holdingId": h, "eventId": buy }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("nothing is held"), "{err}");
    assert!(
        w.call("delete_household_holding", json!({ "holdingId": h }))
            .await
            .unwrap_err()
            .contains("history")
    );
    let empty = w.holding("ERR", "AUD", &[&w.sam]).await;
    w.call("delete_household_holding", json!({ "holdingId": empty }))
        .await
        .unwrap();
    assert!(w.get(&empty).await.is_null());
}

#[tokio::test]
async fn what_does_not_add_up_changes_nothing() {
    let Some(w) = world().await else { return };
    let h = w.holding("BHP.AX", "AUD", &[&w.sam]).await;
    let buy = json!({ "holdingId": h, "kind": "BUY", "date": "2024-01-10", "units": "10",
                      "unitPrice": "45.67" });
    // All or nothing: the good entry isn't kept without the bad one.
    let err = w
        .add(
            json!([buy, { "holdingId": h, "kind": "SELL", "date": "2024-02-01",
                           "units": "11", "unitPrice": "50" }]),
        )
        .await
        .unwrap_err();
    assert!(err.contains("only 10 held"), "{err}");
    assert_eq!(w.get(&h).await["events"], json!([]));

    w.add(json!([buy])).await.unwrap();
    let err = w.add(json!([buy])).await.unwrap_err();
    assert!(err.contains("already recorded"), "{err}");

    // A writer holding an old version writes nothing.
    let mut stale =
        w.f.db()
            .get_household_holdings(&[&h])
            .await
            .unwrap()
            .remove(0)
            .unwrap();
    assert!(
        !w.f.db()
            .save_household_holdings(&[stale.clone()])
            .await
            .unwrap()
    );
    assert!(
        !w.f.db()
            .delete_household_holding(&h, stale.version - 1)
            .await
            .unwrap()
    );
    stale.version += 1;
    assert!(w.f.db().save_household_holdings(&[stale]).await.unwrap());

    // One holding per security and set of owners; owners are then fixed.
    let duplicate = w
        .call(
            "create_household_holding",
            json!({ "instanceId": w.instance, "symbol": "bhp.ax", "name": "BHP",
                    "ownerPersonIds": [w.sam] }),
        )
        .await
        .unwrap_err();
    assert!(duplicate.contains("already a holding"), "{duplicate}");
    let err = w
        .call(
            "update_household_holding",
            json!({ "holdingId": h, "symbol": "BHP.AX", "name": "BHP",
                    "ownerPersonIds": [w.rae] }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("owners can't change"), "{err}");
}

#[tokio::test]
async fn a_joint_foreign_holding_through_a_residency_change() {
    let Some(w) = world().await else { return };
    let h = w.holding("AAPL", "USD", &[&w.sam, &w.rae]).await;
    let buy = json!({ "holdingId": h, "kind": "BUY", "date": "2019-01-10", "units": "10",
                      "unitPrice": "150" });
    let err = w.add(json!([buy])).await.unwrap_err();
    assert!(err.contains("fxRate"), "no rates are loaded: {err}");

    w.f.db()
        .put_household_fx_rates(
            &w.instance,
            "AUDUSD",
            "rba_f11",
            &[
                ("2024-07-01", "0.5", 500_000),
                ("2025-09-01", "0.8", 800_000),
            ]
            .map(|(date, rate, rate_micros)| db::FxRateInput {
                date: date.into(),
                rate: rate.into(),
                rate_micros,
            }),
        )
        .await
        .unwrap();
    let mut buy = buy;
    buy["fxRate"] = json!("0.75");
    w.add(json!([
        buy,
        { "holdingId": h, "kind": "BECAME_RESIDENT", "date": "2024-07-01", "unitPrice": "200",
          "personIds": [w.sam] },
        { "holdingId": h, "kind": "SELL", "date": "2025-09-01", "units": "10",
          "unitPrice": "240" },
    ]))
    .await
    .unwrap();

    let args = json!({ "instanceId": w.instance, "financialYear": 2025 });
    let year = w
        .call("get_household_investment_tax_year", args.clone())
        .await
        .unwrap()["taxYear"]
        .clone();
    // US$2,400 at 0.8 is A$3,000, A$1,500 each. Sam's half was reset to
    // US$1,000 at 0.5, A$2,000; Rae's still cost US$750 at 0.75, A$1,000.
    let person = |id: &str| {
        year["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["personId"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(person(&w.sam)["lossesCents"], 50_000);
    assert_eq!(person(&w.sam)["lossesCarriedForwardCents"], 50_000);
    assert_eq!(person(&w.rae)["discountGainsCents"], 50_000);
    assert_eq!(person(&w.rae)["netCapitalGainCents"], 25_000);
    assert_eq!(year["problems"], json!([]));

    // A read-only connection may have the workbook, and no more.
    let url = call_tool(
        &w.f,
        &w.read_only,
        "get_household_investment_workbook_url",
        args,
    )
    .await
    .unwrap()["url"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(url.contains("Investments-FY2025-26.xlsx"), "{url}");
    let refused = call_tool(
        &w.f,
        &w.read_only,
        "delete_household_holding",
        json!({ "holdingId": h }),
    )
    .await
    .unwrap_err();
    assert!(refused.contains("read-only"), "{refused}");
}

#[tokio::test]
async fn only_members_of_the_household_see_any_of_it() {
    let Some(w) = world().await else { return };
    let h = w.holding("CBA.AX", "AUD", &[&w.sam, &w.rae]).await;
    let one = json!({ "holdingId": h });
    let seen = call_tool(&w.f, &w.outsider, "get_household_holding", one.clone())
        .await
        .unwrap();
    assert!(seen["holding"].is_null());
    for (tool, args) in [
        (
            "list_household_portfolio",
            json!({ "instanceId": w.instance }),
        ),
        ("delete_household_holding", one),
        (
            "get_household_investment_tax_year",
            json!({ "instanceId": w.instance, "financialYear": 2025 }),
        ),
    ] {
        assert!(
            call_tool(&w.f, &w.outsider, tool, args).await.is_err(),
            "{tool}"
        );
    }
    // The right member, the wrong kind of instance or another household.
    let err = w
        .call(
            "list_household_portfolio",
            json!({ "instanceId": w.finance_instance }),
        )
        .await
        .unwrap_err();
    assert!(!err.is_empty());
    let other = world().await.unwrap();
    let err = w
        .call(
            "create_household_holding",
            json!({ "instanceId": w.instance, "symbol": "X", "name": "X",
                    "ownerPersonIds": [other.sam] }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("not a person of this household"), "{err}");
    let theirs = other.holding("X", "AUD", &[&other.sam]).await;
    assert!(
        w.add(
            json!([{ "holdingId": theirs, "kind": "BUY", "date": "2024-01-10",
                       "units": "1", "unitPrice": "1" }])
        )
        .await
        .is_err()
    );

    // Per person: a joint holding is each owner's.
    w.holding("WES.AX", "AUD", &[&w.rae]).await;
    let count = |v: Value| v["portfolio"]["holdings"].as_array().unwrap().len();
    let all = json!({ "instanceId": w.instance });
    let list = w.call("list_household_portfolio", all).await.unwrap();
    assert_eq!(list["portfolio"]["groups"].as_array().unwrap().len(), 2);
    assert_eq!(count(list), 2);
    let sams = json!({ "instanceId": w.instance, "personId": w.sam });
    assert_eq!(
        count(w.call("list_household_portfolio", sams).await.unwrap()),
        1
    );
}
