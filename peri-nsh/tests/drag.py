"""Exercise the actual NSH pointer path against a connected Mini workspace."""

from playwright.sync_api import expect


def exercise_drag(page, shot):
    """Start on the project home with a session, leave the new project open."""
    def button(name):
        return page.get_by_role("button", name=name, exact=True).first

    def box(locator):
        expect(locator).to_be_visible()
        rect = locator.bounding_box()
        assert rect is not None
        return rect

    def center(locator):
        rect = box(locator)
        return rect["x"] + rect["width"] / 2, rect["y"] + rect["height"] / 2

    def drag(source, destination, check=None):
        page.mouse.move(*center(source))
        page.mouse.down()
        try:
            page.mouse.move(*destination, steps=16)
            if check:
                check()
        finally:
            page.mouse.up()

    rail = page.get_by_test_id("sidebar")
    grip = page.get_by_test_id("sidebar-resize")
    projects = page.get_by_test_id("sidebar-project")
    sessions = page.get_by_test_id("sidebar-session")
    expect(sessions.first).to_be_visible()
    original = projects.first.get_attribute("aria-label")
    title = sessions.first.get_attribute("aria-label")
    assert original and title
    destination = "设计评审"
    if button(destination).count():
        destination = "设计评审 · " + str(projects.count() + 1)

    button("新建项目").click()
    page.get_by_role("textbox", name="项目名称", exact=True).fill(destination)
    button("创建项目").click()
    folder = button(destination)
    first = button(original)
    session = button(title)
    expect(folder).to_be_visible()
    first_x, first_y = center(first)

    def show_insertion():
        expect(page.get_by_test_id("sidebar-insertion")).to_be_visible()
        shot("07-insertion")

    drag(folder, (first_x, first_y - 8), show_insertion)
    expect(projects.first).to_have_attribute("aria-label", destination)

    # Dragging a session onto the folder moves it there, even when the folder
    # has no child that could serve as an insertion anchor.
    drag(session, center(folder))

    def check_order():
        expect(projects.first).to_have_attribute("aria-label", destination)
        expect(sessions.first).to_have_attribute("aria-label", title)
        assert center(folder)[1] < center(session)[1] < center(first)[1]

    check_order()
    initial = box(rail)["width"]
    delta = 56 if initial <= 376 else -56
    x, y = center(grip)
    drag(grip, (x + delta, y))
    resized = box(rail)["width"]
    assert abs(resized - initial - delta) <= 2
    button("收起侧栏").click()
    expect(rail).to_have_count(0)
    button("打开侧栏").click()
    expect(rail).to_be_visible()
    # The workspace writer debounces layout preference updates for 150 ms.
    page.wait_for_timeout(400)
    page.reload()
    expect(rail).to_be_visible()
    check_order()
    assert abs(box(rail)["width"] - resized) <= 1
    page.mouse.move(resized + 40, 12)
    shot("08-sidebar")
