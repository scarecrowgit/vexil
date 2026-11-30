#!/usr/bin/env python3
"""Seed a throwaway Flagsmith (fresh container) through its Admin API for the importer tests.

usage: flagsmith-seed.py <api base, e.g. http://127.0.0.1:58000/api/v1/> <manifest.json>

Creates generic test data only (projects `Site` and `Admin`, brands a/b, users @example.com).
The passwords below are test values for a local container that is deleted after the test.
"""
import json
import os
import shlex
import subprocess
import sys
import urllib.error
import urllib.request

BASE = sys.argv[1].rstrip("/") + "/"
OUT = sys.argv[2]
PW = "Vexil-test-pw-123!"  # test value for a local throwaway container
TOKEN = None


def call(method, path, body=None, token=True, env_key=None):
    req = urllib.request.Request(BASE + path.lstrip("/"), method=method)
    req.add_header("Content-Type", "application/json")
    if token and TOKEN:
        req.add_header("Authorization", "Token " + TOKEN)
    if env_key:
        req.add_header("X-Environment-Key", env_key)
    # The self-hosted free plan allows one project; the container runs with E2E_TEST_AUTH_TOKEN,
    # whose header lifts that limit.
    if os.environ.get("SEED_E2E_TOKEN"):
        req.add_header("X-E2E-Test-Auth-Token", os.environ["SEED_E2E_TOKEN"])
    data = json.dumps(body).encode() if body is not None else None
    try:
        with urllib.request.urlopen(req, data) as r:
            text = r.read().decode()
            return json.loads(text) if text else None
    except urllib.error.HTTPError as e:
        raise SystemExit(f"{method} {path} -> {e.code}: {e.read().decode()[:500]}")


def sql(statement):
    """Run SQL in the Flagsmith DB (SEED_SQL_CMD, e.g. `docker exec -i <db> psql -U postgres -d flagsmith`)."""
    cmd = os.environ.get("SEED_SQL_CMD")
    if not cmd:
        raise SystemExit("SEED_SQL_CMD is not set")
    subprocess.run(shlex.split(cmd) + ["-v", "ON_ERROR_STOP=1", "-qc", statement], check=True)


def register(email, first, last):
    r = call("POST", "auth/users/", {"email": email, "password": PW, "re_password": PW,
                                     "first_name": first, "last_name": last}, token=False)
    return r["id"], r.get("key")


owner_id, TOKEN = register("owner@example.com", "Olive", "Owner")
member_id, _ = register("member@example.com", "Sam", "Member")
org = call("POST", "organisations/", {"name": "Test Org"})["id"]
# Add the second user to the organisation (the API only invites by e-mail).
sql(f"""INSERT INTO organisations_userorganisation (date_joined, role, organisation_id, user_id, is_active)
        VALUES (now(), 'USER', {org}, {member_id}, true)""")

site = call("POST", "projects/", {"name": "Site", "organisation": org})["id"]
admin = call("POST", "projects/", {"name": "Admin", "organisation": org})["id"]
envs = {}
for proj, name in [(site, "dev"), (site, "prod"), (admin, "Production")]:
    e = call("POST", "environments/", {"name": name, "project": proj})
    envs[name] = {"id": e["id"], "key": e["api_key"], "project": proj}


def feature(proj, name, **kw):
    body = {"name": name, "type": "STANDARD", **kw}
    return call("POST", f"projects/{proj}/features/", body)["id"]


def env_state(env, fid):
    r = call("GET", f"environments/{envs[env]['key']}/featurestates/?feature={fid}")
    return r["results"][0]["id"]


def set_state(env, fid, enabled, value=None):
    sid = env_state(env, fid)
    body = {"enabled": enabled}
    if value is not None:
        body["feature_state_value"] = value
    call("PATCH", f"environments/{envs[env]['key']}/featurestates/{sid}/", body)
    return sid


F = {}
F["wallet_credit_exchange"] = feature(site, "wallet_credit_exchange", description="Wallet credit exchange")
F["checkout_ab"] = feature(site, "checkout_ab", description="A/B percentage for checkout")
F["limit_items"] = feature(site, "limit_items")
F["max_upload"] = feature(site, "max_upload")
F["promo_video_url"] = feature(site, "promo_video_url")
F["new_locales"] = feature(site, "new_locales")
F["plan_weights"] = feature(site, "plan_weights")
F["dark_mode"] = feature(site, "dark_mode")
F["account_page_enabled."] = feature(site, "account_page_enabled.")
F["explore_card:"] = feature(site, "explore_card:")
F["email_login_disabled"] = feature(site, "email_login_disabled")
F["mixed_thing"] = feature(site, "mixed_thing")
F["admin_wallet"] = feature(admin, "wallet_credit_exchange")

set_state("prod", F["wallet_credit_exchange"], True)
set_state("dev", F["checkout_ab"], True, 40)
set_state("prod", F["checkout_ab"], True, 40)
set_state("dev", F["limit_items"], True, 25)
set_state("prod", F["limit_items"], False, 25)
set_state("prod", F["max_upload"], True, 5000)
set_state("prod", F["promo_video_url"], True, "https://cdn.example.com/a.mp4")
set_state("prod", F["plan_weights"], True, json.dumps({"year_1": 0, "month_1": 0, "month_3": 100}))
set_state("prod", F["dark_mode"], True, True)
set_state("prod", F["account_page_enabled."], True)
set_state("dev", F["mixed_thing"], True, 5)
set_state("prod", F["mixed_thing"], True, "five")
set_state("Production", F["admin_wallet"], True)
call("PUT", f"projects/{site}/features/{F['email_login_disabled']}/",
     {"name": "email_login_disabled", "type": "STANDARD", "is_archived": True, "project": site})

def segment(proj, name, conditions, root="ANY"):
    body = {"name": name, "project": proj, "rules": [
        {"type": "ALL", "rules": [{"type": root, "rules": [], "conditions": conditions}], "conditions": []}]}
    return call("POST", f"projects/{proj}/segments/", body)["id"]

S = {}
S["brand-a"] = segment(site, "brand-a", [{"operator": "EQUAL", "property": "brand", "value": "a"}])
S["brand-b"] = segment(site, "brand-b", [{"operator": "EQUAL", "property": "brand", "value": "b"}])
S["App Version New"] = segment(site, "App Version New",
                               [{"operator": "GREATER_THAN_INCLUSIVE", "property": "app_version", "value": "2.9.0:semver"}])
S["qa users"] = segment(site, "qa users", [{"operator": "REGEX", "property": "uid", "value": "user:4[0-9]"},
                                           {"operator": "IN", "property": "brand", "value": "a,b"}], root="ALL")


def seg_override(env, fid, sid, enabled, value=None, priority=None):
    body = {"feature": fid, "segment": sid, "environment": envs[env]["id"]}
    fs = call("POST", "features/feature-segments/", body)
    if priority is not None:
        call("POST", "features/feature-segments/update-priorities/", [{"id": fs["id"], "priority": priority}])
    st = {"feature": fid, "environment": envs[env]["id"], "feature_segment": fs["id"], "enabled": enabled}
    if value is not None:
        st["feature_state_value"] = ({"type": "int", "integer_value": value} if isinstance(value, int)
                                     else {"type": "unicode", "string_value": value})
    call("POST", "features/featurestates/", st)
    return fs["id"]


seg_override("prod", F["new_locales"], S["brand-b"], True, "de,fr")
seg_override("prod", F["promo_video_url"], S["brand-b"], True, "https://cdn.example.com/b.mp4")
seg_override("prod", F["promo_video_url"], S["brand-a"], False)
seg_override("prod", F["checkout_ab"], S["brand-a"], True, 50)
seg_override("prod", F["wallet_credit_exchange"], S["App Version New"], False)
seg_override("dev", F["wallet_credit_exchange"], S["qa users"], True)


def identity_override(env, identifier, fid, enabled, value=None):
    ident = call("POST", f"environments/{envs[env]['key']}/identities/", {"identifier": identifier})
    body = {"feature": fid, "enabled": enabled}
    if value is not None:
        body["feature_state_value"] = value
    call("POST", f"environments/{envs[env]['key']}/identities/{ident['id']}/featurestates/", body)


identity_override("prod", "user:42", F["checkout_ab"], True, 100)
identity_override("dev", "user:7", F["wallet_credit_exchange"], True)

# Identities without overrides but with stored traits (not imported; sampled by shadow).
for i in range(1000, 1010):
    call("POST", "identities/", {"identifier": f"user:{i}",
                                 "traits": [{"trait_key": "brand", "trait_value": "a" if i % 2 else "b"}]},
         token=False, env_key=envs["prod"]["key"])

call("POST", f"projects/{site}/features/{F['wallet_credit_exchange']}/add-owners/", {"user_ids": [owner_id]})
server_key = call("POST", f"environments/{envs['prod']['key']}/api-keys/", {"name": "backend"})["key"]
call("POST", f"organisations/{org}/master-api-keys/", {"name": "agent-key"})

json.dump({"token": TOKEN, "org": org, "projects": {"site": site, "admin": admin}, "environments": envs,
           "features": F, "segments": S, "owner_id": owner_id, "member_id": member_id,
           "server_key": server_key}, open(OUT, "w"), indent=1)
print("seeded", OUT)
