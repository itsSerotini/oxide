// Sends a test page's results to the runner (served as /resources/testharnessreport.js).
if (window === window.top) {
  setup({ output: false });
  add_completion_callback((tests, harness) => {
    const lines = [[String(harness.status), harness.message || '']];
    for (const t of tests) lines.push([t.status === t.PASS ? 'pass' : 'fail', t.name + '\0' + (t.message || '')]);
    const x = new XMLHttpRequest();
    x.open('POST', 'REPORT');
    x.send(new URLSearchParams(lines).toString());
  });
}
