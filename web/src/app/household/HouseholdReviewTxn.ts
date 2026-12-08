import { graphql } from "react-relay";

/* eslint-disable relay/unused-fields */

/**
 * What the review page reads of a transaction. Spread unmasked
 * (`@relay(mask: false)`) into its query and into each of its mutations, so
 * a mutation's result updates the same records the lists are built from:
 * a confirmed row stops being unconfirmed, and a flagged one gains its flag,
 * without a refetch. The fields are read in `HouseholdReviewPage` and
 * `lib/householdReview`, hence the lint exception.
 */
export const householdReviewTxnFragment = graphql`
  fragment HouseholdReviewTxn_txn on HouseholdTransaction {
    id
    accountId
    postedDate
    amountCents
    currency
    description
    balanceAfterCents
    bankTxnType
    bankCategory
    bankMerchant
    kind
    category
    merchantId
    tags
    beneficiaryPersonId
    essential
    business
    eventId
    spread {
      from
      to
    }
    audCents
    transferTxnId
    refundOfTxnId
    refundedByTxnIds
    splits {
      amountCents
      note
      category
      business
    }
    financeLink {
      kind
      recordId
    }
    provenance {
      field
      source
      confidence
      confirmed
    }
    followUp {
      note
      flaggedAt
    }
  }
`;
