#!/usr/bin/env python3
"""Seed synthetic master data (units, partners, Articles with commercial facts) through the
Master Data HTTP API. Every name, place and mailbox is invented.

The same profile always produces the same data, and reruns only add what is missing:

    ERP4US_SEED_TOKEN=... python3 tools/seed/seed_master_data.py \\
        --tenant <uuid> --organization <uuid> --profile machine-builder

The bearer token comes from --token-env (default ERP4US_SEED_TOKEN) or --token-file and needs
master-data.{unit,partner,article}.register, master-data.{partner,article}.read,
master-data.partner.roles.assign, master-data.article-commercial.write and
master-data.company-profile.{read,write} in that scope.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from decimal import ROUND_HALF_UP, Decimal
import json
import os
from pathlib import Path
import random
import re
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

WORDS = Path(__file__).with_name("master_data_words.json")
CODE = re.compile(r"^[A-Z0-9-]{1,32}$")
UNIT = "EA"
CURRENCY = "EUR"

# Codes and SKUs are numbered from a start; small-shop starts inside machine-builder's ranges on
# purpose, so the same codes exist in both tenants with different records.
PROFILES = {
    "machine-builder": {
        "seed": 633_001,
        "partners": {"customer": (10001, 56), "supplier": (20001, 26), "both": (30001, 4)},
        "articles": {"machine": (1001, 40), "spare_part": (2001, 160), "bought_in_part": (3001, 400)},
    },
    "small-shop": {
        "seed": 633_002,
        "partners": {"customer": (10053, 9), "supplier": (20024, 5), "both": (30004, 1)},
        "articles": {"machine": (1039, 4), "spare_part": (2151, 26), "bought_in_part": (3381, 50)},
    },
}
# The letterhead of each company: invented names, addresses, register entries and bank accounts.
COMPANIES = {
    "machine-builder": {
        "legal_name": "Beispiel Maschinenbau GmbH",
        "address": {"street": "Musterstraße 12", "postal_code": "70565", "city": "Stuttgart", "country": "DE"},
        "contact_lines": ["Phone +49 711 000000-0", "info@machine-builder.example.com",
                          "www.machine-builder.example.com"],
        "vat_id": "DE000000001",
        "register_entry": "Amtsgericht Stuttgart HRB 000001",
        "bank": {"bank_name": "Beispielbank Stuttgart", "iban": "DE22600501010001234567", "bic": "SOLADEST600"},
        "footer_text": "Managing directors: Erika Beispiel, Max Muster",
        "accent_color": "#1F4E79",
    },
    "small-shop": {
        "legal_name": "Kleinwerk Muster KG",
        "address": {"street": "Am Beispielhof 3", "postal_code": "90402", "city": "Nürnberg", "country": "DE"},
        "contact_lines": ["Phone +49 911 000000-0", "post@small-shop.example.org"],
        "vat_id": "DE000000002",
        "register_entry": "Amtsgericht Nürnberg HRA 000002",
        "bank": {"bank_name": "Musterbank Nürnberg", "iban": "DE80760500000007654321", "bic": "SSKNDE77XXX"},
        "accent_color": "#5A3E1B",
    },
}
PARTNER_PREFIX = {"customer": "K", "supplier": "L", "both": "KL"}
ROLES = {"customer": ["customer"], "supplier": ["supplier"], "both": ["customer", "supplier"]}
SKU_PREFIX = {"machine": "MCH", "spare_part": "SPR", "bought_in_part": "PRT", "service": "SRV"}
# Work the company does itself, sold per hour: (name, internal cost, sales price) per H.
SERVICES = [("Installation on site", 58, 95), ("Commissioning", 65, 110), ("Operator training", 50, 85)]
MARGIN = {"machine": (1.18, 1.42), "spare_part": (1.5, 2.2), "bought_in_part": (1.25, 1.6)}


def amount(value):
    """Canonical decimal text: two decimals below 1000, whole units above, no trailing zeros."""
    step = Decimal("1") if value >= 1000 else Decimal("0.01")
    text = format(Decimal(str(value)).quantize(step, rounding=ROUND_HALF_UP), "f")
    return text.rstrip("0").rstrip(".") if "." in text else text


def price(value, per="1", unit=UNIT):
    return {"amount": amount(value), "currency": CURRENCY, "per": {"value": per, "unit": unit}}


def weighted(rng, pairs):
    values, weights = zip(*pairs)
    return rng.choices(values, weights=weights)[0]


def postal(rng, pattern):
    return "".join(str(rng.randrange(10)) if c == "#" else rng.choice("ABCDEFGHJKLMNPRSTVWX") if c == "Z" else c
                   for c in pattern)


def unique(rng, make, used):
    for _ in range(200):
        value = make()
        if value not in used:
            used.add(value)
            return value
    raise ValueError("word lists are too small for this profile")


def generate(profile_name, words=None):
    """Return the deterministic partners and Articles of a profile."""
    profile = PROFILES[profile_name]
    words = words or json.loads(WORDS.read_text(encoding="utf-8"))
    rng = random.Random(profile["seed"])
    countries = words["countries"]
    categories = list(words["supplier_categories"])
    stems, names = set(), set()

    def address(country):
        place = countries[country]
        return {"street": f"{rng.choice(place['streets'])} {rng.randint(1, 140)}",
                "postal_code": postal(rng, place["postal"]), "city": rng.choice(place["cities"]),
                "country": country}

    partners = []
    supplier_index = 0
    for group in ("customer", "supplier", "both"):
        start, count = profile["partners"][group]
        role = "customer" if group == "customer" else "supplier"
        for number in range(start, start + count):
            code = f"{PARTNER_PREFIX[group]}-{number}"
            country = weighted(rng, [(key, value["weight"]) for key, value in countries.items()])
            place = countries[country]
            language = place["language"]
            stem = unique(rng, lambda: rng.choice(words["stem_heads"]) + rng.choice(words["stem_tails"]), stems)
            category = None
            if role == "supplier":
                category = categories[supplier_index % len(categories)]
                supplier_index += 1
                sector = words["supplier_categories"][category][language]
            else:
                sector = rng.choice(words["customer_sectors"][language])
            name = unique(rng, lambda: f"{stem} {sector} {rng.choice(place['forms'])}", names)
            department = rng.choice(words["departments"][role][language])
            mailbox = re.sub(r"[^a-z]+", "-", department.lower()).strip("-")
            domain = "example.com" if number % 2 else "example.org"
            billing = address(country)
            delivery = billing if rng.random() < 0.75 else address(country)
            partners.append({
                "code": code, "name": name, "roles": ROLES[group], "category": category,
                "profile": {
                    "contact": f"{department} <{mailbox}.{code.lower()}@{domain}>",
                    "address": billing, "delivery_address": delivery,
                    "payment_days": weighted(rng, words["payment_days"][role]),
                    "currency": place["currency"], "language": language,
                },
            })

    suppliers = {category: [p["code"] for p in partners if p["category"] == category] for category in categories}
    all_suppliers = [p["code"] for p in partners if p["category"]]

    def supplier_for(category):
        return rng.choice(suppliers.get(category) or all_suppliers)

    def lead_time(category, low=2, high=60):
        first, last = words["supplier_categories"][category]["lead_time"]
        return rng.randint(max(low, first), min(high, last))

    def commercial(kind, cost, per="1"):
        margin = rng.uniform(*MARGIN[kind])
        purchase = price(cost, per)
        sales = price(max(cost * margin, float(purchase["amount"]) * 1.05 + 0.01), per)
        return {"kind": kind, "sales_price": sales, "purchase_price": purchase}

    articles = []
    machine_series = []
    start, count = profile["articles"]["machine"]
    combos = [(family, index) for family in words["machines"] for index in range(len(family["sizes"]))]
    for number, (family, index) in zip(range(start, start + count), rng.sample(combos, count)):
        series = f"{family['series']} {family['sizes'][index]}"
        machine_series.append(series)
        low, high = family["cost"]
        cost = low + (high - low) * index / (len(family["sizes"]) - 1) * rng.uniform(0.85, 1.0)
        articles.append({"sku": f"{SKU_PREFIX['machine']}-{number}", "name": f"{family['name']} {series}",
                         **commercial("machine", round(cost, -2))})

    def parts(kind, families, count, start, name):
        combos = [(family, a, b) for family in families for a in range(len(family["a"]))
                  for b in range(len(family.get("b", machine_series)))]
        for number, (family, a, b) in zip(range(start, start + count), rng.sample(combos, count)):
            text = name(family, a, b)
            low, high = family["price"]
            cost = (low + (high - low) * (a + 1) / len(family["a"])) * rng.uniform(0.8, 1.1)
            category = family["category"]
            facts = commercial(kind, cost, family.get("per", "1"))
            facts["preferred_supplier"] = {"supplier": supplier_for(category),
                                           "lead_time_days": lead_time(category, high=30 if kind == "spare_part" else 60)}
            articles.append({"sku": f"{SKU_PREFIX[kind]}-{number}", "name": text, **facts})

    start, count = profile["articles"]["spare_part"]
    # Spare parts fit one of this company's machines; bought-in parts are catalog items.
    parts("spare_part", words["spare_parts"], count, start,
          lambda family, a, b: f"{family['name']} {family['a'][a]} for {machine_series[b]}")
    start, count = profile["articles"]["bought_in_part"]
    parts("bought_in_part", words["bought_in_parts"], count, start,
          lambda family, a, b: f"{family['name']} {family['a'][a]} {family['b'][b]}")
    # Services come last and draw nothing at random, so the goods above stay the same.
    for number, (name, cost, sales) in enumerate(SERVICES, start=5001):
        articles.append({"sku": f"{SKU_PREFIX['service']}-{number}", "name": name, "kind": "service",
                         "sales_price": price(sales, unit="H"), "purchase_price": price(cost, unit="H")})
    data = {"partners": partners, "articles": articles, "company": COMPANIES[profile_name]}
    validate(data)
    return data


def validate(data):
    codes = [p["code"] for p in data["partners"]]
    skus = [a["sku"] for a in data["articles"]]
    suppliers = {p["code"] for p in data["partners"] if "supplier" in p["roles"]}
    for values in (codes, skus):
        if len(set(values)) != len(values) or not all(CODE.match(value) for value in values):
            raise ValueError("codes and SKUs must be unique and match ^[A-Z0-9-]{1,32}$")
    for item in data["partners"] + data["articles"]:
        if not 1 <= len(item["name"]) <= 120:
            raise ValueError(f"{item.get('code') or item['sku']}: name must have 1-120 characters")
    for article in data["articles"]:
        if Decimal(article["sales_price"]["amount"]) <= Decimal(article["purchase_price"]["amount"]):
            raise ValueError(f"{article['sku']}: sales price must exceed the purchase price")
        supplier = article.get("preferred_supplier")
        if article["kind"] == "bought_in_part" and not (
                supplier and supplier["supplier"] in suppliers and 2 <= supplier["lead_time_days"] <= 60):
            raise ValueError(f"{article['sku']}: bought-in parts need a supplier and 2-60 days lead time")


def counts(data):
    roles = [role for partner in data["partners"] for role in partner["roles"]]
    kinds = [article["kind"] for article in data["articles"]]
    return {"partners": len(data["partners"]), "customers": roles.count("customer"),
            "suppliers": roles.count("supplier"), "articles": len(kinds),
            **{kind: kinds.count(kind) for kind in SKU_PREFIX}}


class SeedError(Exception):
    pass


class Client:
    def __init__(self, base_url, tenant, organization, token):
        self.base = base_url.rstrip("/")
        self.headers = {"Accept": "application/json", "Authorization": f"Bearer {token}",
                        "X-Erp4us-Tenant": tenant, "X-Erp4us-Organization": organization}

    def call(self, method, path, body=None, expect=(200,)):
        headers = dict(self.headers)
        data = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body).encode()
        for attempt in range(5):
            try:
                with urlopen(Request(self.base + path, data=data, headers=headers, method=method),
                             timeout=20) as response:
                    status, raw = response.status, response.read()
            except HTTPError as error:
                status, raw = error.code, error.read()
            except (URLError, TimeoutError, ConnectionError) as error:
                if attempt == 4:
                    raise SeedError(f"{method} {path}: {error}") from None
                time.sleep(0.5 * 2 ** attempt)
                continue
            if status == 503 and attempt < 4:
                time.sleep(0.5 * 2 ** attempt)
                continue
            payload = json.loads(raw) if raw else None
            if status not in expect:
                detail = payload.get("detail") or payload.get("title") if isinstance(payload, dict) else ""
                raise SeedError(f"{method} {path} answered {status}: {detail}")
            return status, payload
        raise SeedError(f"{method} {path}: unavailable")


def list_partners(client):
    found, after = {}, None
    while True:
        query = {"limit": 50, **({"after": after} if after else {})}
        _, page = client.call("GET", f"/v1/partners?{urlencode(query)}")
        found.update((partner["code"], partner) for partner in page["items"])
        after = page["next_after"]
        if not after:
            return found


def seed(client, data, workers=4):
    stats = {"units_created": 0, "partners_created": 0, "roles_added": 0,
             "articles_created": 0, "commercial_set": 0, "company_profile_created": 0}
    status, _ = client.call("GET", "/v1/company-profile", expect=(200, 404))
    if status == 404:
        status, _ = client.call("PUT", "/v1/company-profile", {"expected_revision": 0, **data["company"]},
                                expect=(200, 409))
        stats["company_profile_created"] += status == 200
    for unit in (UNIT, "H"):
        status, _ = client.call("POST", "/v1/units:register", {"code": unit}, expect=(201, 409))
        stats["units_created"] += status == 201

    existing = list_partners(client)
    ids = {}
    for partner in data["partners"]:
        command = {key: partner[key] for key in ("code", "name", "roles", "profile")}
        current = existing.get(partner["code"])
        if current is None:
            status, current = client.call("POST", "/v1/partners:register", command, expect=(201, 409))
            if status == 409:
                current = list_partners(client)[partner["code"]]
            else:
                stats["partners_created"] += 1
        revision = current["revision"]
        for role in partner["roles"]:
            if role not in current["roles"]:
                client.call("POST", f"/v1/partners/{current['id']}/assign-role",
                            {"expected_revision": revision, "role": role}, expect=(204,))
                revision += 1
                stats["roles_added"] += 1
        ids[partner["code"]] = current["id"]

    def article(item):
        status, current = client.call("GET", f"/v1/articles:find-by-sku?{urlencode({'sku': item['sku']})}",
                                      expect=(200, 404))
        created = False
        if status == 404:
            status, current = client.call("POST", "/v1/articles:register",
                                          {"sku": item["sku"], "name": item["name"]}, expect=(201, 409))
            if status == 409:
                _, current = client.call("GET", f"/v1/articles:find-by-sku?{urlencode({'sku': item['sku']})}")
            created = status == 201
        facts = {key: item[key] for key in ("kind", "sales_price", "purchase_price")}
        if "preferred_supplier" in item:
            supplier = item["preferred_supplier"]
            facts["preferred_supplier"] = {"partner_id": ids[supplier["supplier"]],
                                           "lead_time_days": supplier["lead_time_days"]}
        stored = current.get("commercial") or {}
        if {key: stored.get(key) for key in facts} != facts or set(facts) != set(stored) - {"updated_at", "updated_by"}:
            client.call("POST", f"/v1/articles/{current['id']}/set-commercial",
                        {"expected_revision": current["revision"], **facts})
            return created, True
        return created, False

    with ThreadPoolExecutor(max_workers=workers) as pool:
        for created, changed in pool.map(article, data["articles"]):
            stats["articles_created"] += created
            stats["commercial_set"] += changed
    return stats


def read_token(args):
    if args.token_file:
        return Path(args.token_file).read_text(encoding="utf-8").strip()
    value = os.environ.get(args.token_env, "").strip()
    if not value:
        raise SeedError(f"set {args.token_env} or pass --token-file")
    return value


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--base-url", default="http://127.0.0.1:8080")
    parser.add_argument("--tenant")
    parser.add_argument("--organization")
    parser.add_argument("--profile", choices=sorted(PROFILES), required=True)
    parser.add_argument("--token-env", default="ERP4US_SEED_TOKEN", help="environment variable with the bearer token")
    parser.add_argument("--token-file", help="file with the bearer token")
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--dry-run", action="store_true", help="generate and check the data without calling the API")
    parser.add_argument("--json", action="store_true", help="print the summary as JSON")
    args = parser.parse_args(argv)
    if not args.dry_run and not (args.tenant and args.organization):
        parser.error("--tenant and --organization are required unless --dry-run is given")
    data = generate(args.profile)
    summary = {"profile": args.profile, **counts(data)}
    try:
        if not args.dry_run:
            summary.update(seed(Client(args.base_url, args.tenant, args.organization, read_token(args)),
                                data, max(1, args.workers)))
    except SeedError as error:
        sys.exit(f"seed failed: {error}")
    if args.json:
        print(json.dumps(summary, sort_keys=True))
        return summary
    print(f"Profile {summary['profile']}: {summary['partners']} partners "
          f"({summary['customers']} customers, {summary['suppliers']} suppliers), {summary['articles']} articles "
          f"({summary['machine']} machines, {summary['spare_part']} spare parts, "
          f"{summary['bought_in_part']} bought-in parts, {summary['service']} services)")
    if not args.dry_run:
        print(f"Created {summary['units_created']} units, {summary['partners_created']} partners, "
              f"{summary['articles_created']} articles, {summary['company_profile_created']} company profiles; added {summary['roles_added']} roles; "
              f"set commercial facts on {summary['commercial_set']} articles")
    return summary


if __name__ == "__main__":
    main()
