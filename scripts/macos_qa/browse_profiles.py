"""Profile selection and isolation in the existing disposable Browse guest."""

import json
import os
import shlex
import subprocess
import time
from contextlib import closing
from pathlib import Path

from _mcp_stdio import McpClient
from macos_qa.browse import Fixture, stop_service, verify_mcp_click
from macos_qa.packaging import service_pid
from macos_qa.probes import BUILD, wait_for


def verify_brave_launch(root, url):
    """Prove the directory switch with the other window focused in one Brave instance."""
    assert os.environ["SKY_BOX"] == "1"
    command = [
        root / "brave/Brave Browser.app/Contents/MacOS/Brave Browser",
        f"--user-data-dir={root}/brave-data",
        "--no-first-run",
        "--use-mock-keychain",
        "--no-default-browser-check",
    ]
    with subprocess.Popen(
        [*command, "--profile-directory=Default", "about:blank"],
        cwd=root,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) as browser:
        try:
            time.sleep(5)
            assert browser.poll() is None, "Guest Brave exited during startup"
            for i, (directory, page) in enumerate(
                [
                    ("Default", "/default-launch"),
                    ("Profile 1", "/work-launch"),
                    ("Default", "/check-launch"),
                ],
                1,
            ):
                subprocess.run(
                    [*command, "--profile-directory=" + directory, url + page],
                    cwd=root,
                    capture_output=True,
                    check=True,
                    timeout=12,
                )
                wait_for(
                    lambda expected=i: len(Fixture.brave_pages) == expected,
                    f"Brave fixture page {i}",
                    15,
                )
            assert Fixture.brave_pages == [
                "/brave/default-launch",
                "/brave/work-launch",
                "/brave/default-launch",
            ]
            print(
                "PASS Brave Default marker with work focused under one user-data root", flush=True
            )
        finally:
            browser.terminate()
            browser.wait(timeout=15)


def verify_profiles(
    root,
    env,
    config,
    sky,
    service,
    launch,
    browser,
    start,
    relay_status,
    desktop,
    url,
    profile,
    js,
    upgrade,
):
    assert os.environ["SKY_BOX"] == "1"
    home = Path(env["HOME"])
    app = Path("Brave Browser.app/Contents/MacOS/Brave Browser")
    assert not (Path("/Applications") / app).exists()
    # The guest uses Chrome for Testing with the same profile-directory switch.
    # Route only the exact Default launch into its disposable user-data root.
    launcher = home / "Applications" / app
    launcher.parent.mkdir(parents=True)
    launcher.write_text(
        '#!/bin/sh\n[ "$1" = --profile-directory=Default ] || exit 1\nexec '
        + shlex.join(list(map(str, launch)))
        + ' "$@"\n'
    )
    launcher.chmod(0o700)
    other = [
        launch[0],
        f"--user-data-dir={root}/other",
        "--profile-directory=Profile 1",
        *launch[2:],
    ]
    work = start(other)
    links = relay_status()["extension"]["browsers"]
    (second,) = [link for link in links if link["id"] != profile["id"]]
    assert second["name"] == profile["name"]
    assert links[0]["id"] == profile["id"]

    def mark(command, label):
        subprocess.run(
            [*command, url + label], cwd=root, check=True, capture_output=True, timeout=10
        )

    mark(other, "/work")
    mark(launch, "/personal")
    wait_for(lambda: Fixture.marked == {"/personal", "/work"}, "profile labels")
    browser.terminate()
    browser.wait(timeout=15)

    def connected():
        return [b["id"] for b in relay_status()["extension"]["browsers"] if b["connected"]]

    def refuse():
        active = set(connected())

        def state():
            return (
                sorted(
                    (t["browser"], t["targetId"], t["url"])
                    for t in relay_status()["tabs"]
                    if t["browser"] in active
                ),
                Fixture.profile_loads,
                len(Fixture.profile_clicks),
            )

        before = state()
        with closing(
            McpClient([str(sky), "mcp"], base_env=env, cwd=root, gate_deploy=False)
        ) as client:
            client.initialize()
            try:
                result = client.tools_call(
                    3, "browser_open", {"target": "user_chrome", "url": url + "/profile-counter"}
                )
                assert result.get("isError"), "missing or mismatched profile accepted"
                assert state() == before, "profile changed during refusal"
            finally:
                stop_service(service, service_pid(service))

    def offline():
        wait_for(lambda: connected() == [second["id"]], "expected work only")
        refuse()
        print("PASS work alone received no tab", flush=True)

    offline()
    browser = start(launch, pair_extension=False)
    wait_for(lambda: connected() == [second["id"], profile["id"]], "expected work first")
    with subprocess.Popen(
        [sky.parent / "sky-cua-service", "setup-browse"],
        cwd=root,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    ) as setup:
        try:
            time.sleep(3)
            assert setup.poll() is None, "profile setup exited before toolbar lend"
            subprocess.run(
                [BUILD / "BrowseToolbar", str(browser.pid), launch[0]], check=True, timeout=6
            )
            assert setup.wait(timeout=15) == 0, "Default setup failed"
        finally:
            setup.terminate()
    (loan,) = relay_status()["tabs"]
    assert loan["lent"] and loan["browser"] == profile["id"]
    # Revoke the guest's loan using the same toolbar action.
    subprocess.run([BUILD / "BrowseToolbar", str(browser.pid), launch[0]], check=True, timeout=6)
    wait_for(lambda: not relay_status()["tabs"], "setup loan release")

    def click(expected, side):
        before = list(Fixture.profile_clicks)
        with desktop(expected) as (_, client):
            subprocess.run(
                [*js, "profile"],
                env={**env, "QA_EXPECTED_PROFILE": expected["id"]},
                cwd=root,
                check=True,
                timeout=45,
            )
            wait_for(lambda: len(Fixture.profile_clicks) > len(before), "JS profile click")
            assert Fixture.profile_clicks == [*before, "/clicked/" + side]
            before = list(Fixture.profile_clicks)
            verify_mcp_click(client, url + "/profile-counter")
        wait_for(lambda: len(Fixture.profile_clicks) > len(before), "profile click")
        assert Fixture.profile_clicks == [*before, "/clicked/" + side]
        assert any(t["browser"] == expected["id"] for t in relay_status()["tabs"])

    click(profile, "personal")
    default = config.read_text()
    config.write_text(
        default
        + f"browse_id = {json.dumps(second['id'])}\nbrowse_name = {json.dumps(second['name'])}\n"
    )
    click(second, "work")
    if upgrade:
        pin = Path(f"{config}.browse-Brave-Default.json")
        override = Path(f"{config}.browse-override-{second['id']}.json")
        before = {path: path.read_bytes() for path in (config, pin, override)}
        upgrade()
        assert all(path.read_bytes() == data for path, data in before.items())
        click(second, "work")
        config.write_text(default)
        binding = json.loads(before[pin])
        binding["fingerprint"] = "0" * 64
        pin.write_text(json.dumps(binding))
        refuse()
        pin.write_bytes(before[pin])
        click(profile, "personal")
        print("PASS upgraded #112, reused both bindings and rejected changed pairing", flush=True)
    config.write_text(default)
    browser.terminate()
    browser.wait(timeout=15)
    offline()
    browser = start(launch, pair_extension=False)
    wait_for(lambda: connected() == [second["id"], profile["id"]], "Default reconnect")
    work.terminate()
    work.wait(timeout=15)
    wait_for(lambda: connected() == [profile["id"]], "expected Default alone")
    work = start(other, pair_extension=False)
    wait_for(lambda: connected() == [profile["id"], second["id"]], "expected Default first")
    click(profile, "personal")
    work.terminate()
    work.wait(timeout=15)
    browser.terminate()
    browser.wait(timeout=15)
    browser = start(launch, pair_extension=False)
    wait_for(lambda: connected() == [profile["id"]] and not relay_status()["tabs"], "clean Default")
    print(
        "PASS same-name profiles, both startup orders, override, disconnect and recovery",
        flush=True,
    )
    return browser
