"""A parcel in another app's frame: the server started with
``PARCEL_EMBED_ORIGINS``, and a person who signed in at the provider."""

from __future__ import annotations

from conftest import NAMED_APP, Server, content_token, unique_email

PAGE = b"<!doctype html><title>Embedded</title><h1>Shown in a frame</h1>"
FRAME = {
    "Referer": f"{NAMED_APP}/",
    "Sec-Fetch-Site": "same-site",
    "Sec-Fetch-Mode": "navigate",
    "Sec-Fetch-Dest": "iframe",
}


def without(name: str) -> dict[str, str]:
    return {k: v for k, v in FRAME.items() if k != name}


def test_a_named_app_shows_a_signed_in_persons_parcel(embed_server: Server) -> None:
    owner = embed_server.sign_in(unique_email("embedded"))
    published = owner.post(
        "/api/v1/parcels",
        data={"metadata": '{"title": "Embedded", "visibility": "private"}'},
        files={"file": ("index.html", PAGE)},
    )
    assert published.status_code == 201, published.text
    path = f"/embed/p/{published.json()['parcel']['id']}"

    shown = owner.get(path, headers=FRAME)
    assert shown.status_code == 302, shown.text
    assert "set-cookie" not in shown.headers
    link = shown.headers["location"]
    assert link.startswith(f"{embed_server.content_url}/v/")
    with embed_server.content() as browser:
        page = browser.get(link)
    assert page.status_code == 200
    assert b"Shown in a frame" in page.content
    policy = page.headers["content-security-policy"]
    assert policy.endswith(f"frame-ancestors {embed_server.app_url} {NAMED_APP}"), policy

    # Not for a page that isn't the named app's, nor for nobody.
    with embed_server.client() as nobody:
        answers = [
            owner.get(path, headers=without("Referer")),
            owner.get(path, headers=FRAME | {"Referer": "http://localhost:10/"}),
            owner.get(path, headers=without("Sec-Fetch-Site")),
            nobody.get(path, headers=FRAME),
        ]
    for answer in answers:
        assert answer.status_code == 404, answer.text
        assert "location" not in answer.headers
        assert "can't be shown here" in answer.text
    owner.close()

    # The link is a capability, and is in no log line.
    log = embed_server.log_path.read_text()
    assert path in log
    assert content_token(link) not in log


def test_without_the_setting_there_is_no_such_address(server: Server) -> None:
    with server.client() as browser:
        answer = browser.get("/embed/p/abcdefghijkm", headers=FRAME)
    assert answer.status_code == 404
    assert answer.json()["error"]["message"] == "not found"
    assert answer.headers["x-frame-options"] == "DENY"
