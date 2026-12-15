"""Exercise the published landing/playground against a running preview.

Requires Python Playwright and Chrome. Start `npm run build` / `npm run preview`,
then run: python scripts/smoke-browser.py http://127.0.0.1:5190
Set REQUIRE_GPU=1 to require both hardware WebGL2 and WebGPU on a GPU test host.
"""
import os
import re
from pathlib import Path
from statistics import geometric_mean, median
import sys
from playwright.sync_api import sync_playwright, expect

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / 'target/landing-smoke'
BASE = (sys.argv[1] if len(sys.argv) > 1 else 'http://127.0.0.1:5190').rstrip('/')


def sample(page, name, project):
    page.locator('#sample-button').click()
    page.locator(f'[data-sample="{name}"]').click()
    expect(page.locator('#project-name')).to_have_text(project)


def run(page, expected):
    page.locator('#run').click()
    expect(page.locator('#console')).to_contain_text(expected, timeout=30000)


def main():
    sys.stdout.reconfigure(encoding='utf-8')
    OUT.mkdir(parents=True, exist_ok=True)
    fixture = OUT / 'uploaded-project'
    (fixture / 'data').mkdir(parents=True, exist_ok=True)
    (fixture / 'main.py').write_text('import sys\nimport helper\nimport json\nprint("folder-result", helper.double(json.load(open("data/config.json"))["value"]), sys.argv[1])\n', encoding='utf-8')
    (fixture / 'helper.py').write_text('def double(n):\n    return n * 2\n', encoding='utf-8')
    (fixture / 'data/config.json').write_text('{"value":21}', encoding='utf-8')
    with sync_playwright() as p:
        browser = p.chromium.launch(channel=os.environ.get('PLAYWRIGHT_CHANNEL', 'chrome'), headless=True)
        context = browser.new_context(viewport=dict(width=1440, height=1000), reduced_motion='reduce')
        page = context.new_page()
        errors, failed, posts = [], [], []
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.on('response', lambda response: failed.append((response.status, response.url)) if response.status >= 400 else None)
        page.on('request', lambda request: posts.append(request.url) if request.method == 'POST' else None)
        page.goto(BASE + '/')
        # The real playground is the demonstration; no recording of it sits above it.
        assert page.locator('#recorded-demos').count() == 0
        assert page.locator('img[src$=".gif"]').count() == 0
        console = page.locator('.live-examples')
        for sample_id in ('wave', 'colour', 'words'):
            console.get_by_role('button', name=f'{sample_id}.js').click()
            preview = console.locator('.console-result pre').inner_text()
            console.get_by_role('button', name='Run code').click()
            expect(console.locator('.console-result')).to_contain_text('complete', timeout=30000)
            expect(console.locator('.console-result pre')).to_have_text(preview)
        console.get_by_role('button', name='Edit', exact=True).click()
        editor = console.get_by_label('Edit JavaScript')
        editor.fill('console.log(6 * 7)')
        editor.press('Control+Enter')
        expect(console.locator('.console-result pre')).to_have_text('42', timeout=30000)
        console.get_by_role('button', name='colour.js').click()
        expect(console.locator('.console-result pre')).to_have_text('#c4b5fd')
        console.get_by_role('button', name='words.js').click()
        console.get_by_role('button', name='Edit', exact=True).click()
        expect(editor).to_have_value('console.log(6 * 7)')
        console.get_by_role('button', name='Reset').click()
        expect(console.locator('.console-result pre')).to_have_text(preview)
        console.get_by_role('button', name='wave.js').click()
        suites = page.get_by_role('group', name='Benchmark suite')
        builds = page.get_by_role('group', name='ZIPP build')
        development = builds.get_by_role('button', name='Development preview')
        release = builds.get_by_role('button', name='Release v0.0.49')
        expect(development).to_have_attribute('aria-pressed', 'true')
        panel = page.locator('.runtime-panel')
        expect(panel.locator('.speed-row')).to_have_count(5)
        panel.get_by_label('Compare ZIPP with').select_option(label='Bellard’s QuickJS')
        expect(panel.locator('.runtime-summary')).to_contain_text('Bellard’s QuickJS = 1×')
        panel.get_by_label('Workload').select_option('json-large')
        expect(panel.locator('.runtime-summary')).to_contain_text('ms for ZIPP')
        for language, other, count in [('PHP', 'PHP', 4), ('Python', 'CPython', 36)]:
            suites.get_by_role('button', name=language, exact=True).click()
            expect(panel.locator('.runtime-summary')).to_contain_text(f'ZIPP vs {other}')
            expect(panel.locator('.runtime-summary')).to_contain_text(f'{count} of {count}')
            expect(panel.locator('.startup-check')).to_contain_text('36 launches')
            panel.get_by_label('Measure').select_option('wall')
            expect(panel.locator('.runtime-notes')).to_contain_text('startup')
            if not panel.locator('.runtime-details').evaluate('details => details.open'):
                panel.locator('summary').click()
            expect(panel.locator('tbody tr')).to_have_count(count)
            response = page.request.get(panel.locator('.runtime-source a[download]').evaluate('a => a.href'))
            assert response.ok and len(response.json()['rows']) == count and response.json()['reps'] == 12
            release.click()
            expect(panel.get_by_label('Measure')).to_have_value('wall')
            expect(panel.locator('.startup-check')).to_have_count(0)
            expect(panel.locator('.runtime-source')).to_contain_text('6 runs')
            development.click()
        panel.get_by_label('Workload').select_option('macro')
        expect(panel.locator('tbody tr')).to_have_count(6)
        assert 'build=preview' in page.url and 'workload=macro' in page.url and 'measure=wall' in page.url
        page.reload()
        expect(panel.get_by_label('Measure')).to_have_value('wall')
        expect(panel.get_by_label('Workload')).to_have_value('macro')
        suites.get_by_role('button', name='Rust', exact=True).click()
        rust = page.locator('.rust-chart')
        expect(rust.get_by_label('Measure')).to_have_value('work')
        expect(rust.locator('tbody tr')).to_have_count(8)
        expect(rust.locator('.startup-check')).to_contain_text('20 launches')
        expect(rust.locator('thead')).to_contain_text('rustc build')
        expect(rust.locator('.runtime-source a').first).to_have_attribute('href', '/benchmarks/#rust-native')
        response = page.request.get(rust.locator('a[download]').evaluate('a => a.href'))
        assert response.ok
        programs = [row for row in response.json()['rows'] if row['id'] != 'startup']
        assert len(programs) == 8
        ratios = rust.locator('.rust-overview strong')
        for build, measure in [('preview', 'work'), ('preview', 'wall'), ('release', 'wall')]:
            if build == 'release':
                release.click()
                expect(rust.locator('thead')).to_contain_text('ZIPP v0.0.49')
            elif measure == 'wall':
                rust.get_by_label('Measure').select_option(measure)
            expect(rust.get_by_label('Measure')).to_have_value(measure)
            assert 'bench=rust' in page.url and f'build={build}' in page.url
            assert ('measure=wall' in page.url) == (measure == 'wall')
            pairs = [(build, 'native')]
            if build == 'preview':
                pairs.append(('before', 'preview'))
            expect(ratios).to_have_count(len(pairs))
            times = [row[measure + 'Ms'] for row in programs]
            for i, (a, b) in enumerate(pairs):
                expected = geometric_mean(median(t[a]) / median(t[b]) for t in times)
                assert abs(float(ratios.nth(i).inner_text().removesuffix('×')) - expected) < 0.0051
        development.click()
        suites.get_by_role('button', name='Web apps').click()
        plots = page.locator('.release-bench')
        plots.get_by_role('button', name='Whole process').click()
        expect(plots.locator('.release-plots article').first).to_contain_text('6.61% less time')
        release.click()
        expect(plots.locator('.release-plots article').first).to_contain_text('17.12% less time')
        plots.get_by_role('button', name='Warm call').click()
        expect(plots.locator('.more-time')).to_have_count(3)
        plots.get_by_role('button', name='First call').click()
        expect(plots.locator('.chart-note')).to_contain_text('first call')
        page.locator('#playground').scroll_into_view_if_needed()
        frame = page.locator('iframe.project-playground-frame').content_frame
        frame.locator('#status').filter(has_text='languages: javascript, python').wait_for(timeout=60000)
        frame.locator('#sample-button').click()
        frame.locator('[data-sample="python-hello"]').click()
        frame.locator('#project-name').filter(has_text='python-hello').wait_for()
        frame.locator('#run').click()
        frame.locator('#console').filter(has_text='fib(30) = 832040').wait_for(timeout=30000)
        page.locator('#playground').screenshot(path=str(OUT / 'embedded-playground.png'))
        page.locator('.classic-examples > summary').click()
        page.get_by_role('button', name='Run with ZIPP').click()
        expect(page.get_by_label('Zipp console output')).to_contain_text('SAVE GAME', timeout=30000)
        page.locator('.classic-examples > summary').click()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'desktop overflow'
        page.set_viewport_size(dict(width=390, height=844))
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'mobile landing overflow'
        page.locator('#playground').screenshot(path=str(OUT / 'embedded-mobile.png'))
        print('Landing page, embedded Python, desktop/mobile layout passed.', flush=True)

        page.goto(BASE + '/benchmarks/#preview')
        for width in (375, 1024, 1440):
            page.set_viewport_size(dict(width=width, height=844))
            assert page.evaluate('document.documentElement.scrollWidth <= document.documentElement.clientWidth'), (
                f'benchmark guide overflow at {width}px')
            for table in ('preview', 'runtimes', 'preview-apps'):
                assert page.locator(f'#{table} .table-scroll').evaluate('el => el.scrollWidth <= el.clientWidth'), (
                    f'{table} table overflow at {width}px')
        page.set_viewport_size(dict(width=390, height=844))
        page.locator('#preview tr').filter(has_text='CPython').get_by_role('link', name='Whole process').click()
        expect(development).to_have_attribute('aria-pressed', 'true')
        expect(panel.get_by_label('Measure')).to_have_value('wall')
        expect(panel.locator('.runtime-summary')).to_contain_text('36 of 36')
        assert page.evaluate('document.documentElement.scrollWidth <= document.documentElement.clientWidth'), 'mobile chart overflow'
        suites.get_by_role('button', name='Rust', exact=True).click()
        expect(rust.locator('tbody tr')).to_have_count(8)
        for width in (320, 390):
            page.set_viewport_size(dict(width=width, height=844))
            assert suites.evaluate('el => el.scrollWidth <= el.clientWidth'), f'suite tabs overflow at {width}px'
            assert page.evaluate('document.documentElement.scrollWidth <= document.documentElement.clientWidth'), (
                f'Rust chart overflow at {width}px')
        print('Benchmark tables, mobile guide links and chart selection passed.', flush=True)

        page.goto(BASE + '/playground')
        expect(page.locator('#status')).to_contain_text('languages:', timeout=60000)
        assert page.url.endswith('/playground/'), page.url
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'mobile playground overflow'
        picker = page.locator('#sample-button')
        search = page.locator('#sample-filter')
        picker.click()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'mobile sample list overflow'
        search.fill('nonexistent')
        expect(page.locator('#sample-empty')).to_be_visible()
        search.fill('python maze')
        expect(page.locator('[data-sample]:visible')).to_have_count(1)
        search.press('ArrowDown')
        expect(page.locator('[data-sample="py-maze"]')).to_be_focused()
        page.keyboard.press('Escape')
        expect(picker).to_be_focused()
        picker.click()
        search.fill('rosette')
        search.press('Enter')
        expect(page.locator('#project-name')).to_have_text('js-rosette')
        run(page, '9 petals in 5 layers')
        page.set_viewport_size(dict(width=1400, height=960))
        sample(page, 'javascript-hello', 'js-hello')
        run(page, 'fib(20) = 6765')
        for name, project in [('python', 'python-balls'), ('javascript', 'js-balls'), ('ant', 'langtons-ant')]:
            sample(page, name, project)
            run(page, 'running frames')
            expect(page.locator('#frame-stats')).not_to_be_empty(timeout=30000)
            assert not page.locator('#console .error').count(), page.locator('#console').inner_text()
            page.locator('#stop').click()
        page.locator('#folder-input').set_input_files(str(fixture))
        page.locator('#project-name').filter(has_text='uploaded-project').wait_for()
        page.locator('#program-args').fill('uploaded')
        run(page, 'folder-result 42 uploaded')
        assert 'config.json' in page.locator('#file-list').inner_text()
        page.reload()
        expect(page.locator('#status')).to_contain_text('languages:', timeout=60000)
        page.locator('#program-args').fill('uploaded')
        run(page, 'folder-result 42 uploaded')
        assert not posts, f'Unexpected upload requests: {posts}'
        print('Clean route, JavaScript, nested Python folder/data/imports/arguments and reload passed.', flush=True)

        # A real browser writeback must preserve empty files and explicit deletion.
        vfs = OUT / 'vfs-project'
        vfs.mkdir(exist_ok=True)
        (vfs / 'main.py').write_text('import os\nopen("created.txt", "w").close()\nopen("truncate.txt", "w").close()\nos.remove("delete.txt")\nos.rename("old.txt", "new.txt")\nprint("vfs-done")\n', encoding='utf-8')
        for name in ['truncate.txt', 'delete.txt', 'old.txt']:
            (vfs / name).write_text('fixture', encoding='utf-8')
        page.locator('#folder-input').set_input_files(str(vfs))
        expect(page.locator('#project-name')).to_have_text('vfs-project')
        run(page, 'vfs-done')
        expect(page.locator('#file-list')).to_contain_text('created.txt')
        listing = page.locator('#file-list').inner_text()
        assert 'new.txt' in listing and 'truncate.txt' in listing, listing
        assert 'delete.txt' not in listing and 'old.txt' not in listing, listing
        print('Browser VFS create-empty, truncate, delete and rename passed.', flush=True)

        sample(page, 'gpu', 'gpu-compute')
        backends = ['wasm', 'webgl2', 'webgpu'] if os.environ.get('REQUIRE_GPU') == '1' else ['wasm']
        for backend in backends:
            page.locator('#gpu-backend').select_option(backend)
            run(page, f'GPU compute: {backend}')
            expect(page.locator('#console')).to_contain_text('Life generation 1:', timeout=60000)
            expect(page.locator('#frame-stats')).not_to_be_empty(timeout=30000)
            console = page.locator('#console').inner_text()
            assert 'life stopped:' not in console, console
            assert not page.locator('#console .error').count(), console
            print(f'{backend}: {console}', flush=True)
            page.screenshot(path=str(OUT / f'playground-{backend}.png'))
            page.locator('#stop').click()
        page.locator('#program-args').fill('')
        sample(page, 'torch', 'torch-inference')
        for backend in backends:
            page.locator('#gpu-backend').select_option(backend)
            run(page, f'Torch inference: {backend}')
            expect(page.locator('#console')).to_contain_text('matches eager: True', timeout=30000)
            assert not page.locator('#console .error').count(), page.locator('#console').inner_text()
            page.screenshot(path=str(OUT / f'torch-{backend}.png'))
            page.locator('#stop').click()
        sample(page, 'training', 'torch-training')
        for backend in backends:
            page.locator('#gpu-backend').select_option(backend)
            run(page, f'GPU training: {backend}')
            expect(page.locator('#console')).to_contain_text('step 100 / 100', timeout=120000)
            console = page.locator('#console').inner_text()
            losses = [float(value) for value in re.findall(r'loss ([0-9.]+)', console)]
            assert len(losses) == 5 and losses[-1] < losses[0] / 4, console
            assert not page.locator('#console .error').count(), console
            page.locator('#file-list').get_by_text('model.py', exact=True).click()
            page.screenshot(path=str(OUT / f'training-{backend}.png'))
            print(f'{backend}: training loss {losses[0]} -> {losses[-1]} over 100 steps', flush=True)
            page.locator('#stop').click()
        assert not errors, errors
        assert not failed, failed
        browser.close()
        print('PASS: published playground, numerical results, GPU animation, no failed requests or page errors.', flush=True)


if __name__ == '__main__':
    main()
