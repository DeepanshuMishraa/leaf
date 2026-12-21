"""Browser checks for a local `wrangler dev` on port 8787. Run with Python Playwright and Chromium."""

import unittest
from datetime import datetime, timezone

from playwright.sync_api import expect, sync_playwright


class LeafSite(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.runtime = sync_playwright().start()
        cls.browser = cls.runtime.chromium.launch()

    @classmethod
    def tearDownClass(cls):
        cls.browser.close()
        cls.runtime.stop()

    def setUp(self):
        self.page = self.browser.new_page(
            base_url="http://127.0.0.1:8787",
            reduced_motion="reduce",
            permissions=["clipboard-write", "clipboard-read"],
        )
        self.errors = []
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        self.page.route("https://**/*", lambda route: route.abort())
        self.page.route("**/api/sponsor", lambda r: r.fulfill(status=503, json={"error": {"message": "Test only"}}))
        self.page.route("**/api/favicon?*", lambda route: route.abort())
        self.page.route("**/api/sponsors", lambda r: r.fulfill(json={
            "people": [{"name": "A Reader"}],
            "companies": [{"name": "Example", "domain": "example.org", "url": "https://example.org/leaf"}],
        }))

    def tearDown(self):
        self.page.close()
        self.assertEqual(self.errors, [])

    def test_pages_load_the_same_kobbe_tracker_once(self):
        page = self.page
        tracker = "https://app.kobbe.io/tracker.js"
        requests = []

        def serve_tracker(route):
            requests.append(route.request.frame.url)
            route.fulfill(body="", content_type="text/javascript")

        page.route(tracker, serve_tracker)
        token = None
        for path in ("/", "/docs", "/docs/extensions", "/terminal-document-reader", "/sponsor"):
            requests.clear()
            page.goto(path)
            self.assertEqual(requests, [page.url])
            tag = page.locator(f'script[src="{tracker}"][defer]')
            expect(tag).to_have_count(1)
            current = tag.get_attribute("data-token")
            self.assertTrue(current and (token is None or current == token))
            token = current

    def test_the_custom_install_menu_copies_only_the_selected_command(self):
        page = self.page
        page.goto("/")
        expect(page.locator("footer, select, .mast [href='#install'], section#install")).to_have_count(0)
        picker = page.locator(".method")
        picker.click(button="right")
        expect(page.locator("#methods")).to_be_visible()
        page.keyboard.press("ArrowDown")
        expect(page.locator('[data-method="brew"]')).to_be_focused()
        page.keyboard.press("Escape")
        expect(picker).to_be_focused()
        expect(page.locator("#methods")).to_be_hidden()
        for method, command in (
            ("windows", "irm https://leaf.dipxsy.app/install.ps1 | iex"),
            ("brew", "brew install deepanshumishraa/tap/leaf"),
            ("cargo", "cargo install leaf-reader --locked --git https://github.com/DeepanshuMishraa/leaf"),
            ("shell", "curl -fsSL https://leaf.dipxsy.app | sh"),
        ):
            picker.click()
            item = page.locator(f'#methods [data-method="{method}"]')
            item.click()
            expect(item).to_have_attribute("aria-checked", "true")
            expect(page.locator("#methods")).to_be_hidden()
            expect(page.locator("#install code")).to_have_text(command)
            expect(page.locator("#rex-command")).to_have_text("leaf rex install")
            expect(page.locator("#manager-command")).to_have_text("leaf extension manage")
            page.locator(".hero .copy").click()
            expect(page.locator(".hero .copy.done")).to_be_visible()
            self.assertEqual(page.evaluate("navigator.clipboard.readText()"), command)

    def test_rex_plugin_is_linked_from_the_hero_and_palette_actions_open_guides(self):
        page = self.page
        page.goto("/")
        expect(page.locator(".hero .analytics")).to_have_text("Site analytics by Kobbe")
        expect(page.locator('#nav a[href="#rex"]')).to_be_visible()
        page.locator(".hero .rex-link").click()
        expect(page.locator("#rex-title")).to_be_in_viewport()
        page.get_by_role("button", name="Copy Rex plugin command").click()
        expect(page.locator("#rex .copy.done")).to_be_visible()
        self.assertEqual(page.evaluate("navigator.clipboard.readText()"), "leaf rex install")
        search = page.get_by_role("searchbox", name="Search Leaf actions in Rex")
        search.fill("missing action")
        expect(page.locator(".rex-palette [role=status]")).to_contain_text("No matching actions")
        search.fill("git")
        expect(page.locator(".rex-palette a:visible")).to_have_count(1)
        search.press("ArrowDown")
        expect(page.get_by_role("link", name="Leaf: Git Workspace")).to_be_focused()
        page.keyboard.press("Enter")
        expect(page.locator("h1")).to_contain_text("leaf git")

    def test_screenshot_deck_matches_each_feature_and_supports_keyboard_and_playback(self):
        page = self.page
        page.goto("/")
        expect(page.locator("#play")).to_have_accessible_name("Play slideshow")
        sources = page.locator(".catalog a[href^='/shots/']").evaluate_all("links => links.map(a => a.href)")
        shown = []
        front = page.locator('.sheet[data-depth="0"]')
        for _ in sources:
            shown.append(front.locator("img").evaluate("img => img.src"))
            item = page.locator("#feature").get_attribute("href")
            self.assertEqual(page.locator(item + " a[href^='/shots/']").evaluate("a => a.href"), shown[-1])
            page.locator("#next").click()
        self.assertCountEqual(shown, sources)
        page.locator("#next").press("ArrowLeft")
        expect(page.locator("#position")).to_have_text("13 / 13")
        page.locator("#previous").click()
        front.click()
        expect(page.locator("#preview img")).to_have_attribute("src", shown[-2])
        page.keyboard.press("Escape")
        page.locator("#play").click()
        expect(page.locator("#play")).to_have_accessible_name("Pause slideshow")
        page.locator(".timer circle").evaluate("circle => circle.getAnimations()[0].finish()")
        expect(page.locator("#position")).to_have_text("13 / 13")
        page.locator("#play").click()
        expect(page.locator("#play")).to_have_accessible_name("Play slideshow")

    def test_feature_links_and_navigation_fit_small_screens(self):
        page = self.page
        page.set_viewport_size({"width": 375, "height": 800})
        page.goto("/#design")
        expect(page.locator("#design[open]")).to_be_visible()
        page.locator('#design a[href="/shots/design.webp"]').click()
        page.wait_for_function("document.querySelector('#preview img').naturalWidth > 0")
        page.keyboard.press("Escape")
        page.locator("#menu").click()
        page.locator("#nav summary").click()
        page.locator('#nav [href="/terminal-document-reader"]').click()
        expect(page.locator("main h1")).to_contain_text("Read PDFs")
        for path in ["/", "/sponsor", "/review-coding-agent-plans", "/terminal-document-reader"]:
            page.goto(path)
            page.evaluate("document.fonts.ready")
            self.assertEqual(page.evaluate("document.documentElement.scrollWidth"), 375, path)

    def test_the_neon_sponsor_pill_sits_between_the_nav_and_headline_and_follows_the_theme(self):
        page = self.page
        for scheme, logo in (("light", "/art/neon-logomark-light-color.svg"), ("dark", "/art/neon-logomark-dark-color.svg")):
            page.emulate_media(color_scheme=scheme)
            page.goto("/")
            pill = page.locator("a.sponsored")
            expect(pill).to_have_attribute("href", "https://neon.com")
            expect(pill).to_have_text("Sponsored by Neon")
            page.wait_for_function("document.querySelector('.sponsored img').naturalWidth > 0")
            self.assertTrue(page.evaluate("document.querySelector('.sponsored img').currentSrc").endswith(logo))
            mast = page.locator(".mast").bounding_box()
            box = pill.bounding_box()
            self.assertGreater(box["y"], mast["y"] + mast["height"])
            self.assertLess(box["y"] + box["height"], page.locator("#headline").bounding_box()["y"])

    def test_every_page_follows_device_theme_changes_without_a_toggle(self):
        page = self.page
        for path in ("/", "/docs", "/docs/git-workspace", "/sponsor"):
            page.emulate_media(color_scheme="dark")
            page.goto(path)
            expect(page.locator(".theme, [data-theme]")).to_have_count(0)
            expect(page.locator("html")).to_have_css("background-color", "rgb(28, 28, 28)")
            expect(page.locator("h1")).to_have_css("color", "rgb(229, 229, 229)")
            if path == "/":
                expect(page.locator(".hero .lede")).to_have_css("color", "rgb(161, 161, 161)")
            page.emulate_media(color_scheme="light")
            expect(page.locator("html")).to_have_css("background-color", "rgb(250, 249, 245)")
            expect(page.locator("h1")).to_have_css("color", "rgb(27, 28, 24)")
            page.emulate_media(color_scheme="dark")
            expect(page.locator("html")).to_have_css("background-color", "rgb(28, 28, 28)")

    def test_docs_search_opens_a_guide_and_copies_the_full_prompt(self):
        page = self.page
        page.goto("/")
        expect(page.locator(".extension-heading .beta")).to_have_text("Beta")
        page.locator(".guides summary").click()
        page.get_by_role("link", name="All guides").click()
        search = page.get_by_role("searchbox")
        search.fill("leaf git workspace")
        expect(page.locator(".topic:visible")).to_have_count(1)
        search.fill("nonexistent tool")
        expect(page.locator("#empty")).to_be_visible()
        search.fill("leaf extension manage")
        expect(page.locator(".topic:visible")).to_have_count(1)
        search.fill("clock")
        page.locator('.topic[href="/docs/extensions"]').click()
        page.get_by_role("button", name="Copy prompt").click()
        expect(page.locator(".prompt")).to_have_text("Copied!")
        contents = page.evaluate("navigator.clipboard.readText()")
        self.assertIn("Source: https://leaf.dipxsy.app/docs/extensions", contents)
        self.assertIn("leaf extension manage", contents)
        self.assertIn("Clock is an optional example, not a built-in.", contents)
        self.assertIn("leaf clock --timezone Asia/Kolkata", contents)
        self.assertIn("## Update or remove a command", contents)
        self.assertIn("https://leaf.dipxsy.app/docs/write-an-extension", contents)
        self.assertNotIn("Copy prompt", contents)

    def test_every_article_is_on_site_and_can_be_copied_without_clipboard_access(self):
        page = self.page
        page.goto("/docs")
        paths = page.locator(".topic").evaluate_all("items => items.map(a => a.pathname)")
        self.assertTrue({"/docs/diffs", "/docs/git-workspace", "/docs/extensions", "/docs/lookup"}.issubset(paths))
        page.add_init_script("Object.defineProperty(navigator, 'clipboard', {value: undefined})")
        for path in paths:
            with self.subTest(guide=path):
                self.assertEqual(page.goto(path).status, 200)
                expect(page.locator('article a[href^="https://github.com"]')).to_have_count(0)
                page.locator(".prompt").click()
                text = page.locator("#manual-copy textarea").input_value()
                self.assertIn(page.locator("h1").inner_text(), text)
                for block in page.locator("article pre").all_text_contents():
                    self.assertIn("```\n" + block + "\n```", text)

    def test_extension_preview_tracks_the_selected_zone_and_copies_its_command(self):
        page = self.page
        page.clock.set_fixed_time(datetime(2026, 12, 16, 12, 0, 30, tzinfo=timezone.utc))
        page.goto("/")
        page.locator('#nav a[href="#extensions"]').click()
        expect(page.locator(".clock-head")).to_contain_text("Example extension")
        expect(page.locator("#manager-command")).to_be_visible()
        page.get_by_role("button", name="Copy extension manager command").click()
        expect(page.locator(".extension-info .copy.done")).to_be_visible()
        self.assertEqual(page.evaluate("navigator.clipboard.readText()"), "leaf extension manage")
        expect(page.locator("#clock-time")).to_have_text("17:30:30")
        expect(page.locator("#hour-hand")).to_have_attribute("transform", "rotate(165 320 469)")
        page.get_by_role("button", name="Next time zone").click()
        expect(page.locator("#clock-time")).to_have_text("21:00:30")
        expect(page.locator("#hour-hand")).to_have_attribute("transform", "rotate(270 320 469)")
        page.get_by_role("button", name="Copy Clock command").click()
        expect(page.locator(".clock .copy.done")).to_be_visible()
        self.assertEqual(page.evaluate("navigator.clipboard.readText()"), "leaf clock --timezone Asia/Tokyo")
        page.get_by_role("button", name="Previous time zone").click()
        expect(page.locator("#clock-command")).to_have_text("leaf clock --timezone Asia/Kolkata")
        expect(page.locator(".clock .copy.done")).to_have_count(0)
        page.locator(".clock summary").click()
        expect(page.locator(".clock details > code")).to_have_text("leaf extension install ./extensions/community/clock")
        page.locator(".extension-guides summary").first.click()
        expect(page.get_by_text("leaf open extensions", exact=True)).to_be_visible()

    def test_sponsors_and_checkout_return_use_the_same_wall(self):
        page = self.page
        page.goto("/")
        company = page.locator("#backers a").first
        expect(company).to_have_attribute("href", "https://example.org/leaf")
        expect(company).to_have_attribute("data-tip", "example.org/leaf")
        expect(page.locator("#company-list")).to_have_text("Example")
        page.evaluate("""sessionStorage.setItem('leaf-sponsor-pending', JSON.stringify({ name: 'A Reader' }))""")
        page.goto("/?sponsor=done&status=succeeded")
        expect(page.locator("#toast")).to_contain_text("Thank you")
        expect(page.locator("#sponsor-list")).to_have_text("A Reader")
        page.wait_for_function("!sessionStorage.getItem('leaf-sponsor-pending')")
        page.goto("/?sponsor=done&status=cancelled")
        expect(page.locator("#toast")).to_contain_text("Nothing was charged")

    def test_contributors_survive_an_api_outage_and_live_credits_are_cached(self):
        page = self.page
        page.goto("/")
        expect(page.locator("#people a").first).to_be_attached()
        page.route("**/contributors?per_page=100", lambda r: r.fulfill(json=[
            {"type": "User", "login": "ExampleReader"},
            {"type": "Bot", "login": "ExampleBot"},
        ]))
        page.route("**/commits?per_page=100", lambda r: r.fulfill(json=[
            {"author": {"type": "User", "login": "examplereader"}},
            {"author": {"type": "User", "login": "RecentContributor"}},
        ]))
        page.reload()
        expect(page.locator("#people a")).to_have_count(2)
        page.unroute("**/contributors?per_page=100")
        page.unroute("**/commits?per_page=100")
        page.reload()
        expect(page.locator("#people a")).to_have_count(2)
        expect(page.locator('#people [aria-label="@RecentContributor"]')).to_be_attached()

    def test_github_star_count_uses_the_badge_when_github_rate_limits(self):
        page = self.page
        page.route("https://api.github.com/repos/DeepanshuMishraa/leaf", lambda r: r.fulfill(status=403))
        page.route("https://img.shields.io/**", lambda r: r.fulfill(json={"message": "942"}))
        page.goto("/")
        expect(page.locator("#github span")).to_have_text("942")
        expect(page.locator("#github .star")).to_be_visible()
        page.route("https://api.github.com/repos/DeepanshuMishraa/leaf", lambda r: r.fulfill(json={"stargazers_count": 1001}))
        page.reload()
        expect(page.locator("#github span")).to_have_text("1,001")

    def test_sponsor_form_switches_between_company_and_individual(self):
        page = self.page
        page.goto("/sponsor?as=company")
        expect(page.locator("#sp-go")).to_have_text("Sponsor $29")
        page.locator('[name="name"]').fill("Example")
        expect(page.locator("#pass-name")).to_have_text("Example")
        page.locator("#sp-go").click()
        expect(page.locator("#sp-err")).to_contain_text("website")
        page.locator("#who-person").check()
        page.locator('[name="custom"]').fill("12.34")
        expect(page.locator("#sp-go")).to_have_text("Sponsor $12.34")
        expect(page.locator("#pass-amount")).to_have_text("$12.34")
        page.locator('[name="email"]').fill("reader@example.org")
        with page.expect_request("**/api/sponsor") as request:
            page.locator("#sp-go").click()
        self.assertEqual(request.value.post_data_json["cents"], 1234)
        expect(page.locator("#sp-err")).to_have_text("Test only")


if __name__ == "__main__":
    unittest.main()
