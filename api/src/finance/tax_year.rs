//! The figures behind the tax-year workbook (`downloadTaxWorkbook`): one
//! Australian financial year (1 July – 30 June) of a finance instance, laid
//! out the way a sole trader's accountant asks for it — sales, cost of sales
//! and expenses, itemised and totalled by the lines of the ATO's Business and
//! professional items schedule ([`db::TaxLabel`]).
//!
//! A pure function over rows the caller has already read, like
//! [`crate::finance::report`]; [`crate::finance::workbook`] turns the result
//! into a spreadsheet. Every amount is integer cents.
//!
//! - **Income** is GST-exclusive (GST collected isn't income). On the cash
//!   basis it's every payment received in the year less its GST share
//!   ([`report::payment_gst_cents`]); on the accrual basis it's every invoice
//!   issued in the year, net of the credit notes issued in it.
//! - **Expenses** are every expense dated in the year that isn't an asset,
//!   at [`db::Expense::deductible_cents`], totalled by tax label. Vehicle
//!   trips are expenses (motor vehicle) and also get their own log.
//! - **Assets** are listed apart, at the business share of their cost; the
//!   accountant decides how each is written off.
//! - **Debtors** are every invoice issued by 30 June with something still
//!   owed *as at* 30 June — payments and credit notes after it don't count.

use std::collections::HashMap;

use crate::db;
use crate::finance::csv::Directory;
use crate::finance::report::{self, Basis};

/// An Australian financial year, named by the calendar year it starts in:
/// `2025` is 1 July 2025 – 30 June 2026.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FinancialYear(pub i32);

impl FinancialYear {
    /// The years the workbook accepts — wide enough for any real business,
    /// narrow enough that a typo is refused rather than read as year 20255.
    pub fn new(start_year: i32) -> Result<Self, String> {
        if (2000..=2100).contains(&start_year) {
            Ok(Self(start_year))
        } else {
            Err("Choose a financial year between 2000 and 2100".to_string())
        }
    }
    /// `YYYY-07-01`.
    pub fn from(self) -> String {
        format!("{}-07-01", self.0)
    }
    /// `YYYY-06-30`, the following calendar year.
    pub fn to(self) -> String {
        format!("{}-06-30", self.0 + 1)
    }
    /// `2025–26`.
    pub fn label(self) -> String {
        format!("{}–{:02}", self.0, (self.0 + 1) % 100)
    }
}

/// Who the workbook is for, as its summary prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Business {
    pub name: String,
    pub abn: Option<String>,
    pub gst_registered: bool,
    pub currency: String,
}

/// A finalized invoice issued in the year.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaleRow {
    pub number: String,
    pub issue_date: String,
    pub client: String,
    pub project: String,
    pub brand: Option<String>,
    pub ex_gst_cents: i64,
    pub gst_cents: i64,
    pub total_cents: i64,
    /// Credit notes against it issued by 30 June.
    pub credited_cents: i64,
    /// Payments against it received by 30 June.
    pub paid_cents: i64,
    /// Still owed as at 30 June.
    pub balance_cents: i64,
}

/// A payment received in the year.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaymentRow {
    pub date: String,
    pub invoice: String,
    pub client: String,
    pub project: String,
    pub amount_cents: i64,
    pub gst_cents: i64,
    pub ex_gst_cents: i64,
}

/// A credit note issued in the year.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreditNoteRow {
    pub number: String,
    pub issue_date: String,
    pub invoice: String,
    pub client: String,
    pub reason: String,
    pub ex_gst_cents: i64,
    pub gst_cents: i64,
    pub total_cents: i64,
}

/// An invoice with something owed as at 30 June.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebtorRow {
    pub invoice: String,
    pub issue_date: String,
    pub due_date: String,
    pub client: String,
    pub total_cents: i64,
    pub balance_cents: i64,
}

/// An expense (not an asset) dated in the year — a purchase or a vehicle
/// trip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpenseRow {
    pub date: String,
    pub category: &'static str,
    pub tax_label: db::TaxLabel,
    /// Blank for a vehicle trip.
    pub supplier: String,
    /// A trip's is its business purpose and distance × rate.
    pub description: String,
    pub project: String,
    pub brand: Option<String>,
    pub amount_cents: i64,
    pub gst_cents: i64,
    pub business_use_percent: u32,
    pub gst_claimed_cents: i64,
    pub deductible_cents: i64,
    pub receipts: usize,
    pub rebilled: bool,
}

/// An asset bought in the year.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRow {
    pub date: String,
    pub category: &'static str,
    pub supplier: String,
    pub description: String,
    pub project: String,
    pub brand: Option<String>,
    pub amount_cents: i64,
    pub gst_cents: i64,
    pub business_use_percent: u32,
    pub gst_claimed_cents: i64,
    /// The business share of its cost, less GST claimed back — what the
    /// accountant writes off or depreciates.
    pub cost_cents: i64,
    pub receipts: usize,
}

/// A cents-per-km trip in the year.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TripRow {
    pub date: String,
    pub purpose: String,
    pub project: String,
    pub distance_tenths_km: i64,
    pub rate_cents_per_km: i64,
    pub amount_cents: i64,
}

/// Everything the workbook prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaxYearReport {
    pub year: FinancialYear,
    pub basis: Basis,
    pub business: Business,
    /// Whether rows carry a brand column — only when the instance has more
    /// than its default brand.
    pub has_brands: bool,
    pub sales: Vec<SaleRow>,
    pub payments: Vec<PaymentRow>,
    pub credit_notes: Vec<CreditNoteRow>,
    pub debtors: Vec<DebtorRow>,
    pub expenses: Vec<ExpenseRow>,
    pub assets: Vec<AssetRow>,
    pub trips: Vec<TripRow>,
    /// Business income for the year on `basis`, GST-exclusive.
    pub income_cents: i64,
    /// Deductible expenses by tax label, every label in schedule order
    /// (zero where there were none).
    pub expenses_by_label: Vec<(db::TaxLabel, i64)>,
    pub total_expenses_cents: i64,
    /// `income_cents − total_expenses_cents`, before any asset write-off.
    pub net_income_cents: i64,
    pub total_assets_cents: i64,
    pub total_debtors_cents: i64,
    pub total_trip_tenths_km: i64,
}

/// The rows a [`TaxYearReport`] is built from. `invoices` are every
/// finalized invoice of the instance and `credit_notes` every credit note —
/// a payment in the year can be against an invoice from an earlier one;
/// `expenses` need only cover the year.
pub struct Inputs<'a> {
    pub year: FinancialYear,
    pub basis: Basis,
    pub instance: &'a db::Instance,
    pub invoices: &'a [db::Invoice],
    pub credit_notes: &'a [db::CreditNote],
    pub expenses: &'a [db::Expense],
    pub directory: &'a Directory,
}

fn in_year(date: &str, from: &str, to: &str) -> bool {
    date >= from && date <= to
}

fn owned(s: Option<&str>) -> String {
    s.unwrap_or_default().to_string()
}

pub fn build(inputs: Inputs<'_>) -> TaxYearReport {
    let Inputs {
        year,
        basis,
        instance,
        invoices,
        credit_notes,
        expenses,
        directory,
    } = inputs;
    let (from, to) = (year.from(), year.to());
    let gst_registered = instance.gst_registered;
    let has_brands = !instance.brands.is_empty();
    let default_name = instance
        .business_name
        .clone()
        .unwrap_or_else(|| instance.name.clone());
    let brand_name = |id: Option<&str>| -> Option<String> {
        has_brands.then(|| match id {
            None => default_name.clone(),
            Some(id) => instance
                .brands
                .iter()
                .find(|b| b.id == id)
                .map(|b| b.name.clone())
                .unwrap_or_else(|| id.to_string()),
        })
    };
    let invoice_number = |inv: &db::Invoice| inv.display_number.clone().unwrap_or_default();
    let numbers: HashMap<&str, &db::Invoice> =
        invoices.iter().map(|i| (i.id.as_str(), i)).collect();

    // Credit notes by invoice, as at 30 June.
    let mut credited_by: HashMap<&str, i64> = HashMap::new();
    for n in credit_notes.iter().filter(|n| n.issue_date <= to) {
        *credited_by.entry(n.invoice_id.as_str()).or_default() += n.total_cents;
    }
    let paid_by = |inv: &db::Invoice| -> i64 {
        inv.payments
            .iter()
            .filter(|p| p.date <= to)
            .map(|p| p.amount_cents)
            .sum()
    };
    let balance_at = |inv: &db::Invoice| -> i64 {
        inv.total_cents.unwrap_or(0)
            - credited_by.get(inv.id.as_str()).copied().unwrap_or(0)
            - paid_by(inv)
    };

    let mut issued: Vec<&db::Invoice> = invoices
        .iter()
        .filter(|i| i.status == db::InvoiceStatus::Finalized)
        .collect();
    issued.sort_by(|a, b| {
        a.issue_date
            .cmp(&b.issue_date)
            .then(a.number.cmp(&b.number))
    });

    let sales: Vec<SaleRow> = issued
        .iter()
        .filter(|i| {
            i.issue_date
                .as_deref()
                .is_some_and(|d| in_year(d, &from, &to))
        })
        .map(|inv| {
            let (project, client) = directory.names(Some(&inv.project_id));
            let total = inv.total_cents.unwrap_or(0);
            let gst = inv.gst_cents.unwrap_or(0);
            SaleRow {
                number: invoice_number(inv),
                issue_date: owned(inv.issue_date.as_deref()),
                client: owned(client),
                project: owned(project),
                brand: brand_name(inv.brand_id.as_deref()),
                ex_gst_cents: total - gst,
                gst_cents: gst,
                total_cents: total,
                credited_cents: credited_by.get(inv.id.as_str()).copied().unwrap_or(0),
                paid_cents: paid_by(inv),
                balance_cents: balance_at(inv),
            }
        })
        .collect();

    let mut payments: Vec<PaymentRow> = issued
        .iter()
        .flat_map(|inv| inv.payments.iter().map(move |p| (inv, p)))
        .filter(|(_, p)| in_year(&p.date, &from, &to))
        .map(|(inv, p)| {
            let (project, client) = directory.names(Some(&inv.project_id));
            let gst = report::payment_gst_cents(inv, p.amount_cents);
            PaymentRow {
                date: p.date.clone(),
                invoice: invoice_number(inv),
                client: owned(client),
                project: owned(project),
                amount_cents: p.amount_cents,
                gst_cents: gst,
                ex_gst_cents: p.amount_cents - gst,
            }
        })
        .collect();
    payments.sort_by(|a, b| a.date.cmp(&b.date).then(a.invoice.cmp(&b.invoice)));

    let mut notes: Vec<&db::CreditNote> = credit_notes
        .iter()
        .filter(|n| in_year(&n.issue_date, &from, &to))
        .collect();
    notes.sort_by(|a, b| {
        a.issue_date
            .cmp(&b.issue_date)
            .then(a.number.cmp(&b.number))
    });
    let credit_notes: Vec<CreditNoteRow> = notes
        .into_iter()
        .map(|n| {
            let (_, client) = directory.names(Some(&n.project_id));
            CreditNoteRow {
                number: n.display_number.clone(),
                issue_date: n.issue_date.clone(),
                invoice: numbers
                    .get(n.invoice_id.as_str())
                    .map(|i| invoice_number(i))
                    .unwrap_or_default(),
                client: owned(client),
                reason: n.reason.clone(),
                ex_gst_cents: n.subtotal_cents,
                gst_cents: n.gst_cents,
                total_cents: n.total_cents,
            }
        })
        .collect();

    let debtors: Vec<DebtorRow> = issued
        .iter()
        .filter(|i| i.issue_date.as_deref().is_some_and(|d| d <= to.as_str()))
        .filter(|i| balance_at(i) > 0)
        .map(|inv| {
            let (_, client) = directory.names(Some(&inv.project_id));
            DebtorRow {
                invoice: invoice_number(inv),
                issue_date: owned(inv.issue_date.as_deref()),
                due_date: owned(inv.due_date.as_deref()),
                client: owned(client),
                total_cents: inv.total_cents.unwrap_or(0),
                balance_cents: balance_at(inv),
            }
        })
        .collect();

    let mut dated: Vec<&db::Expense> = expenses
        .iter()
        .filter(|e| in_year(&e.fields.date, &from, &to))
        .collect();
    dated.sort_by(|a, b| {
        a.fields
            .date
            .cmp(&b.fields.date)
            .then(a.created_at.cmp(&b.created_at))
    });

    let mut expense_rows = Vec::new();
    let mut assets = Vec::new();
    let mut trips = Vec::new();
    for e in dated {
        let (project, _) = directory.names(e.fields.project_id.as_deref());
        let project = owned(project);
        let brand = brand_name(e.fields.brand_id.as_deref());
        let description = owned(e.fields.description.as_deref());
        let supplier = match &e.fields.detail {
            db::ExpenseDetail::Purchase { supplier, .. } => supplier.clone(),
            db::ExpenseDetail::VehicleKm { .. } => String::new(),
        };
        if e.is_asset() {
            assets.push(AssetRow {
                date: e.fields.date.clone(),
                category: e.fields.category.label(),
                supplier,
                description,
                project,
                brand,
                amount_cents: e.total_cents(),
                gst_cents: e.gst_cents(),
                business_use_percent: e.business_use_percent(),
                gst_claimed_cents: e.claimable_gst_cents(gst_registered),
                cost_cents: e.deductible_cents(gst_registered),
                receipts: e.receipts.len(),
            });
            continue;
        }
        let description = match &e.fields.detail {
            db::ExpenseDetail::VehicleKm {
                distance_tenths_km,
                rate_cents_per_km,
            } => {
                trips.push(TripRow {
                    date: e.fields.date.clone(),
                    purpose: description.clone(),
                    project: project.clone(),
                    distance_tenths_km: *distance_tenths_km,
                    rate_cents_per_km: *rate_cents_per_km,
                    amount_cents: e.total_cents(),
                });
                format!(
                    "{description} ({} km × {rate_cents_per_km}c)",
                    crate::finance::vehicle::format_distance_km(*distance_tenths_km)
                )
            }
            db::ExpenseDetail::Purchase { .. } => description,
        };
        expense_rows.push(ExpenseRow {
            date: e.fields.date.clone(),
            category: e.fields.category.label(),
            tax_label: e.fields.category.tax_label(),
            supplier,
            description,
            project,
            brand,
            amount_cents: e.total_cents(),
            gst_cents: e.gst_cents(),
            business_use_percent: e.business_use_percent(),
            gst_claimed_cents: e.claimable_gst_cents(gst_registered),
            deductible_cents: e.deductible_cents(gst_registered),
            receipts: e.receipts.len(),
            rebilled: e.billable_item_id.is_some(),
        });
    }
    // Grouped by schedule line (its order), then by date, so the sheet reads
    // like the summary.
    expense_rows.sort_by(|a, b| a.tax_label.cmp(&b.tax_label).then(a.date.cmp(&b.date)));

    let income_cents = match basis {
        Basis::Cash => payments.iter().map(|p| p.ex_gst_cents).sum(),
        Basis::Accrual => {
            sales.iter().map(|s| s.ex_gst_cents).sum::<i64>()
                - credit_notes.iter().map(|n| n.ex_gst_cents).sum::<i64>()
        }
    };
    let expenses_by_label: Vec<(db::TaxLabel, i64)> = db::TaxLabel::ALL
        .into_iter()
        .map(|l| {
            let total = expense_rows
                .iter()
                .filter(|r| r.tax_label == l)
                .map(|r| r.deductible_cents)
                .sum();
            (l, total)
        })
        .collect();
    let total_expenses_cents = expenses_by_label.iter().map(|(_, c)| c).sum();

    TaxYearReport {
        year,
        basis,
        business: Business {
            name: default_name.clone(),
            abn: instance.business_abn.clone(),
            gst_registered,
            currency: instance.currency_or_default().to_string(),
        },
        has_brands,
        income_cents,
        net_income_cents: income_cents - total_expenses_cents,
        total_expenses_cents,
        expenses_by_label,
        total_assets_cents: assets.iter().map(|a| a.cost_cents).sum(),
        total_debtors_cents: debtors.iter().map(|d| d.balance_cents).sum(),
        total_trip_tenths_km: trips.iter().map(|t| t.distance_tenths_km).sum(),
        sales,
        payments,
        credit_notes,
        debtors,
        expenses: expense_rows,
        assets,
        trips,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn instance(gst_registered: bool) -> db::Instance {
        db::Instance {
            id: "i".into(),
            name: "Fictional".into(),
            slug: "fictional".into(),
            kind: db::InstanceKind::Finance,
            public_submission_enabled: false,
            from_name: String::new(),
            signature: String::new(),
            created_at: 0,
            deleted: false,
            business_name: Some("Fictional Trades".into()),
            business_abn: Some("12 345 678 901".into()),
            business_address: None,
            business_phone: None,
            business_email: None,
            payment_details: None,
            gst_registered,
            currency: None,
            payment_terms_days: None,
            broadcast_senders: vec![],
            brands: vec![],
            household_events: vec![],
            number_format: db::NumberFormat::default(),
        }
    }

    pub(crate) fn invoice(
        id: &str,
        issue: &str,
        total: i64,
        gst: i64,
        payments: &[(&str, i64)],
    ) -> db::Invoice {
        db::Invoice {
            id: id.into(),
            instance_id: "i".into(),
            project_id: "p".into(),
            status: db::InvoiceStatus::Finalized,
            version: 2,
            item_ids: vec![],
            created_by_user_id: "u".into(),
            created_at: 0,
            updated_at: 0,
            list_key: db::issued_list_key(issue, 1),
            reference: None,
            notes: None,
            number: Some(1),
            display_number: Some(id.to_uppercase()),
            issue_date: Some(issue.into()),
            snapshot: None,
            total_cents: Some(total),
            finalized_at: None,
            finalized_by_user_id: None,
            settled_date: None,
            pdf_s3_key: None,
            due_date: Some(issue.into()),
            gst_cents: Some(gst),
            payments: payments
                .iter()
                .map(|(date, amount)| db::InvoicePayment {
                    id: format!("{id}-{date}"),
                    date: (*date).into(),
                    amount_cents: *amount,
                    note: None,
                    recorded_by_user_id: "u".into(),
                    recorded_at: 0,
                })
                .collect(),
            credited_cents: 0,
            credited_gst_cents: 0,
            sent_at: None,
            sent_to: vec![],
            brand_id: None,
        }
    }

    pub(crate) fn purchase(date: &str, category: db::ExpenseCategory, total: i64) -> db::Expense {
        db::Expense {
            id: format!("e-{date}-{total}"),
            instance_id: "i".into(),
            fields: db::ExpenseFields {
                project_id: None,
                date: date.into(),
                category,
                description: None,
                detail: db::ExpenseDetail::Purchase {
                    supplier: "Supplier".into(),
                    total_cents: total,
                    gst_cents: Some(total / 11),
                    business_use_percent: None,
                    gst_not_claimable: false,
                    asset: false,
                },
                brand_id: None,
            },
            billable_item_id: None,
            receipts: vec![],
            created_by_user_id: "u".into(),
            created_at: 0,
            updated_at: 0,
        }
    }

    fn report(
        basis: Basis,
        gst_registered: bool,
        invoices: &[db::Invoice],
        expenses: &[db::Expense],
    ) -> TaxYearReport {
        let instance = instance(gst_registered);
        build(Inputs {
            year: FinancialYear(2025),
            basis,
            instance: &instance,
            invoices,
            credit_notes: &[],
            expenses,
            directory: &Directory::default(),
        })
    }

    #[test]
    fn a_financial_year_runs_july_to_june() {
        let y = FinancialYear::new(2025).unwrap();
        assert_eq!(
            (y.from().as_str(), y.to().as_str()),
            ("2025-07-01", "2026-06-30")
        );
        assert_eq!(y.label(), "2025–26");
        assert!(FinancialYear::new(20255).is_err());
    }

    #[test]
    fn cash_income_is_payments_in_the_year_less_their_gst() {
        let invoices = [
            // Issued last year, paid this year: income this year.
            invoice("a", "2025-06-20", 11_000, 1_000, &[("2025-07-05", 11_000)]),
            // Issued this year, half paid this year, half next year.
            invoice(
                "b",
                "2026-06-01",
                22_000,
                2_000,
                &[("2026-06-15", 11_000), ("2026-07-02", 11_000)],
            ),
        ];
        let r = report(Basis::Cash, true, &invoices, &[]);
        assert_eq!(r.income_cents, 10_000 + 10_000);
        assert_eq!(r.payments.len(), 2);
        assert_eq!(r.sales.len(), 1);
        assert_eq!(r.sales[0].paid_cents, 11_000);
        assert_eq!(r.sales[0].balance_cents, 11_000);
        // Owed at 30 June, though paid since.
        assert_eq!(r.debtors.len(), 1);
        assert_eq!(r.total_debtors_cents, 11_000);

        let r = report(Basis::Accrual, true, &invoices, &[]);
        assert_eq!(r.income_cents, 20_000);
    }

    #[test]
    fn expenses_total_by_tax_label_and_assets_stay_apart() {
        let mut laptop = purchase("2025-08-01", db::ExpenseCategory::ToolsEquipment, 220_000);
        if let db::ExpenseDetail::Purchase { asset, .. } = &mut laptop.fields.detail {
            *asset = true;
        }
        let trip = db::Expense {
            fields: db::ExpenseFields {
                category: db::ExpenseCategory::VehicleKm,
                description: Some("Client visit".into()),
                detail: db::ExpenseDetail::VehicleKm {
                    distance_tenths_km: 1_000,
                    rate_cents_per_km: 88,
                },
                ..purchase("2025-09-01", db::ExpenseCategory::VehicleKm, 0).fields
            },
            ..purchase("2025-09-01", db::ExpenseCategory::VehicleKm, 0)
        };
        let expenses = [
            purchase(
                "2025-07-10",
                db::ExpenseCategory::SoftwareSubscriptions,
                1_100,
            ),
            purchase("2025-07-11", db::ExpenseCategory::Materials, 5_500),
            purchase("2026-07-01", db::ExpenseCategory::Materials, 9_900), // next year
            laptop,
            trip,
        ];
        // Not registered: deductible is the GST-inclusive amount.
        let r = report(Basis::Cash, false, &[], &expenses);
        let by = |l: db::TaxLabel| r.expenses_by_label.iter().find(|(x, _)| *x == l).unwrap().1;
        assert_eq!(by(db::TaxLabel::CostOfSales), 5_500);
        assert_eq!(by(db::TaxLabel::AllOther), 1_100);
        assert_eq!(by(db::TaxLabel::MotorVehicle), 8_800);
        assert_eq!(r.total_expenses_cents, 5_500 + 1_100 + 8_800);
        assert_eq!(r.net_income_cents, -r.total_expenses_cents);
        assert_eq!(r.assets.len(), 1);
        assert_eq!(r.total_assets_cents, 220_000);
        assert_eq!(r.trips.len(), 1);
        assert_eq!(r.total_trip_tenths_km, 1_000);
        // Sorted by schedule line: cost of sales first.
        assert_eq!(r.expenses[0].tax_label, db::TaxLabel::CostOfSales);
        assert!(
            r.expenses
                .iter()
                .any(|e| e.description == "Client visit (100 km × 88c)")
        );

        // Registered: the GST comes back, so it isn't deducted.
        let r = report(Basis::Cash, true, &[], &expenses);
        assert_eq!(r.total_assets_cents, 200_000);
        assert_eq!(r.total_expenses_cents, 5_000 + 1_000 + 8_800);
    }

    #[test]
    fn brands_appear_only_with_a_second_brand() {
        let r = report(
            Basis::Cash,
            false,
            &[],
            &[purchase("2025-07-10", db::ExpenseCategory::Other, 100)],
        );
        assert!(!r.has_brands);
        assert_eq!(r.expenses[0].brand, None);
    }
}
