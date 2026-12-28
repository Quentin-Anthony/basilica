#!/usr/bin/env python3
"""Refuse a tplr-sdk release file that would not sign in to production.

The Auth0 tenant is compiled into the native module, and an sdist is compiled
on the customer's machine. A wheel must hold the production domain and no
`*.auth0.com` tenant (development and staging use those); an sdist must have
production as its build default.

Usage: check-sign-in-domain.py <wheel or sdist>...
"""

import sys
import tarfile
import zipfile

PRODUCTION = b"auth.basilica.ai"
OTHER_TENANT = b".auth0.com"
BUILD_DEFAULT = "/crates/basilica-common/src/auth_build.rs"


def signing_in_code(path):
    """The part of a release file that decides the tenant, by member name."""
    if path.endswith(".whl"):
        with zipfile.ZipFile(path) as wheel:
            return {
                name: wheel.read(name)
                for name in wheel.namelist()
                if name.startswith("tplr/_basilica.") and not name.endswith(".pyi")
            }
    with tarfile.open(path, "r:gz") as sdist:
        return {
            member.name: sdist.extractfile(member).read()
            for member in sdist
            if member.isfile() and member.name.endswith(BUILD_DEFAULT)
        }


def problem(path):
    code = signing_in_code(path)
    if not code:
        return "has no sign-in code to check"
    for name, content in code.items():
        if PRODUCTION not in content:
            return f"{name} does not hold {PRODUCTION.decode()}"
        if OTHER_TENANT in content:
            return f"{name} names an Auth0 tenant other than production"
    return None


def main(paths):
    if not paths:
        sys.exit("usage: check-sign-in-domain.py <wheel or sdist>...")
    problems = [f"{path}: {found}" for path in paths if (found := problem(path))]
    if problems:
        sys.exit("\n".join(problems))
    print(f"{len(paths)} file(s) sign in to {PRODUCTION.decode()}")


if __name__ == "__main__":
    main(sys.argv[1:])
