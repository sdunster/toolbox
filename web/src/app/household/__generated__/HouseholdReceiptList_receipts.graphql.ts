/**
 * @generated SignedSource<<489420af2468ca951ffb78d1581868b3>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ReaderFragment } from 'relay-runtime';
export type HouseholdReceiptLineKind = "DISCOUNT" | "OTHER" | "PRODUCT" | "ROUNDING" | "SHIPPING" | "SURCHARGE" | "TAX" | "TIP" | "%future added value";
import { FragmentRefs } from "relay-runtime";
export type HouseholdReceiptList_receipts$data = ReadonlyArray<{
  readonly currency: string | null | undefined;
  readonly filename: string | null | undefined;
  readonly hasFile: boolean;
  readonly id: string;
  readonly items: ReadonlyArray<{
    readonly amountCents: number;
    readonly kind: HouseholdReceiptLineKind;
    readonly line: number;
    readonly name: string;
    readonly quantity: string | null | undefined;
    readonly unit: string | null | undefined;
  }>;
  readonly merchantName: string | null | undefined;
  readonly purchasedOn: string | null | undefined;
  readonly text: string | null | undefined;
  readonly totalCents: number | null | undefined;
  readonly " $fragmentType": "HouseholdReceiptList_receipts";
}>;
export type HouseholdReceiptList_receipts$key = ReadonlyArray<{
  readonly " $data"?: HouseholdReceiptList_receipts$data;
  readonly " $fragmentSpreads": FragmentRefs<"HouseholdReceiptList_receipts">;
}>;

const node: ReaderFragment = {
  "argumentDefinitions": [],
  "kind": "Fragment",
  "metadata": {
    "plural": true
  },
  "name": "HouseholdReceiptList_receipts",
  "selections": [
    {
      "alias": null,
      "args": null,
      "kind": "ScalarField",
      "name": "id",
      "storageKey": null
    },
    {
      "alias": null,
      "args": null,
      "kind": "ScalarField",
      "name": "hasFile",
      "storageKey": null
    },
    {
      "alias": null,
      "args": null,
      "kind": "ScalarField",
      "name": "filename",
      "storageKey": null
    },
    {
      "alias": null,
      "args": null,
      "kind": "ScalarField",
      "name": "text",
      "storageKey": null
    },
    {
      "alias": null,
      "args": null,
      "kind": "ScalarField",
      "name": "merchantName",
      "storageKey": null
    },
    {
      "alias": null,
      "args": null,
      "kind": "ScalarField",
      "name": "purchasedOn",
      "storageKey": null
    },
    {
      "alias": null,
      "args": null,
      "kind": "ScalarField",
      "name": "totalCents",
      "storageKey": null
    },
    {
      "alias": null,
      "args": null,
      "kind": "ScalarField",
      "name": "currency",
      "storageKey": null
    },
    {
      "alias": null,
      "args": null,
      "concreteType": "HouseholdReceiptItem",
      "kind": "LinkedField",
      "name": "items",
      "plural": true,
      "selections": [
        {
          "alias": null,
          "args": null,
          "kind": "ScalarField",
          "name": "line",
          "storageKey": null
        },
        {
          "alias": null,
          "args": null,
          "kind": "ScalarField",
          "name": "kind",
          "storageKey": null
        },
        {
          "alias": null,
          "args": null,
          "kind": "ScalarField",
          "name": "name",
          "storageKey": null
        },
        {
          "alias": null,
          "args": null,
          "kind": "ScalarField",
          "name": "quantity",
          "storageKey": null
        },
        {
          "alias": null,
          "args": null,
          "kind": "ScalarField",
          "name": "unit",
          "storageKey": null
        },
        {
          "alias": null,
          "args": null,
          "kind": "ScalarField",
          "name": "amountCents",
          "storageKey": null
        }
      ],
      "storageKey": null
    }
  ],
  "type": "HouseholdReceipt",
  "abstractKey": null
};

(node as any).hash = "8e0d542bf326e8913dc82d4dda7347cb";

export default node;
