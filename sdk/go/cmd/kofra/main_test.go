package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/TogetherWeOwn/kofra-api/sdk/go/internal/mocktest"
)

type result struct {
	code           int
	stdout, stderr string
}

func cli(t *testing.T, env map[string]string, stdin string, args ...string) result {
	t.Helper()
	var out, errOut bytes.Buffer
	code := run(context.Background(), args, strings.NewReader(stdin), &out, &errOut, func(k string) string { return env[k] })
	return result{code, out.String(), errOut.String()}
}

func mockEnv(t *testing.T) map[string]string {
	return map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": mocktest.Start(t)}
}

func TestUsageErrorsExit2(t *testing.T) {
	env := map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": "http://127.0.0.1:9"}
	cases := [][]string{
		{},
		{"nope"},
		{"buckets"},
		{"buckets", "nope"},
		{"buckets", "get"},
		{"buckets", "get", "a", "b"},
		{"buckets", "list", "--nope", "1"},
		{"buckets", "list", "--dry-run"},
		{"buckets", "create"},
		{"buckets", "create", "--body", "[1]"},
		{"buckets", "get", "backups", "--body", "{}"},
		{"buckets", "list", "--limit"},
	}
	for _, args := range cases {
		r := cli(t, env, "", args...)
		if r.code != exitUsage || r.stderr == "" {
			t.Errorf("kofra %s: exit %d, stderr %q; want exit 2 with a message", strings.Join(args, " "), r.code, r.stderr)
		}
	}
}

func TestHelpGoesToStdout(t *testing.T) {
	for _, args := range [][]string{{"help"}, {"--help"}, {"buckets", "--help"}, {"buckets", "delete", "--help"}} {
		r := cli(t, nil, "", args...)
		if r.code != exitOK || !strings.Contains(r.stdout, "delete") {
			t.Errorf("kofra %s: exit %d, stdout %q", strings.Join(args, " "), r.code, r.stdout)
		}
	}
	r := cli(t, nil, "", "help")
	for _, c := range commands {
		if !strings.Contains(r.stdout, "kofra "+c.resource+" "+c.name) {
			t.Errorf("help does not list kofra %s %s", c.resource, c.name)
		}
	}
}

func TestKeyCreateHelp(t *testing.T) {
	r := cli(t, nil, "", "keys", "create", "--help")
	if r.code != exitOK || r.stderr != "" {
		t.Fatalf("help: exit %d, stderr %q", r.code, r.stderr)
	}
	const examplePrefix = "  kofra keys create --body '"
	_, example, ok := strings.Cut(r.stdout, examplePrefix)
	if !ok {
		t.Fatalf("missing copyable command in help: %s", r.stdout)
	}
	body, _, ok := strings.Cut(example, "'\n")
	if !ok {
		t.Fatalf("missing end of example command: %s", example)
	}
	for _, want := range []string{"keys:write", "Kofra console", "Read and write", "s3_endpoint", "secret_access_key", "shown only once"} {
		if !strings.Contains(r.stdout, want) {
			t.Errorf("help lacks %q: %s", want, r.stdout)
		}
	}
	r = cli(t, mockEnv(t), "", "keys", "create", "--body", body, "--json")
	var key struct {
		ID              string `json:"id"`
		S3Endpoint      string `json:"s3_endpoint"`
		SecretAccessKey string `json:"secret_access_key"`
	}
	if err := json.Unmarshal([]byte(r.stdout), &key); r.code != exitOK || err != nil || key.ID == "" || key.S3Endpoint == "" || key.SecretAccessKey == "" {
		t.Fatalf("example failed: exit %d, decode error %v, stderr %q", r.code, err, r.stderr)
	}
}

func TestKeyCreateConfirmationGuidance(t *testing.T) {
	const problem = `{"code":"confirmation_required","detail":"A person must confirm this action in the console.","docs_url":"https://docs.example.test/errors/confirmation_required","hint":"Do this in the console.","request_id":"req_example","retryable":false,"status":403,"title":"Confirmation required","type":"about:blank"}`
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/problem+json")
		w.WriteHeader(http.StatusForbidden)
		_, _ = io.WriteString(w, problem)
	}))
	defer srv.Close()
	env := map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": srv.URL}
	for _, jsonMode := range []bool{false, true} {
		args := []string{"keys", "create", "--body", `{"grants":[{"bucket":"backups","access":"read_write"}]}`}
		if jsonMode {
			args = append(args, "--json")
		}
		r := cli(t, env, "", args...)
		if r.code != exitAPI || !strings.Contains(r.stderr, "select Read and write for your bucket") || !strings.Contains(r.stderr, "request_id: req_example") {
			t.Errorf("key creation: exit %d, stderr %q", r.code, r.stderr)
		}
		var compact bytes.Buffer
		if jsonMode {
			if err := json.Compact(&compact, []byte(r.stdout)); err != nil || compact.String() != problem {
				t.Errorf("expected the original problem JSON, got %q (%v)", r.stdout, err)
			}
		} else if r.stdout != "" {
			t.Errorf("unexpected stdout: %q", r.stdout)
		}
	}
	r := cli(t, env, "", "buckets", "delete", "backups", "--yes")
	if r.code != exitAPI || !strings.Contains(r.stderr, "Do this in the console.") || strings.Contains(r.stderr, "Read and write") {
		t.Errorf("bucket deletion: exit %d, stderr %q", r.code, r.stderr)
	}
}

// The client retries a write whose answer was lost. The API then repeats its
// first answer without the secret, which it never keeps.
func TestALostSecretIsAnError(t *testing.T) {
	const (
		key    = `{"id":"AKVL000000000001","secret_access_key":%s}`
		token  = `{"id":"tok_1","token":%s}`
		create = `{}`
	)
	cases := []struct {
		args         []string
		answer, hint string
	}{
		{[]string{"keys", "create", "--body", create}, key, "kofra keys revoke AKVL000000000001 --yes"},
		{[]string{"keys", "rotate", "AKVL000000000009"}, key, "kofra keys revoke AKVL000000000001 --yes"},
		{[]string{"tokens", "create", "--body", create}, token, "kofra tokens revoke tok_1 --yes"},
		{[]string{"tokens", "roll", "tok_9", "--yes"}, token, "kofra tokens roll tok_1 --yes"},
	}
	for _, c := range cases {
		for _, lost := range []bool{true, false} {
			var keys []string
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				keys = append(keys, r.Header.Get("Idempotency-Key"))
				if lost && len(keys) == 1 {
					panic(http.ErrAbortHandler)
				}
				secret := `"example-secret"`
				if lost {
					secret = "null"
				}
				w.Header().Set("Content-Type", "application/json")
				w.WriteHeader(http.StatusCreated)
				_, _ = fmt.Fprintf(w, c.answer, secret)
			}))
			env := map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": srv.URL}
			r := cli(t, env, "", append(c.args, "--json")...)
			srv.Close()
			if !strings.Contains(r.stdout, `"id"`) {
				t.Errorf("%v: the answer is missing from stdout %q", c.args, r.stdout)
			}
			if !lost {
				if r.code != exitOK || r.stderr != "" {
					t.Errorf("%v with its secret: exit %d, stderr %q", c.args, r.code, r.stderr)
				}
				continue
			}
			if len(keys) != 2 || keys[0] == "" || keys[0] != keys[1] {
				t.Errorf("%v: want one retry with the same Idempotency-Key, got %q", c.args, keys)
			}
			if r.code != exitAPI || !strings.Contains(r.stderr, "lost") || !strings.Contains(r.stderr, c.hint) {
				t.Errorf("%v without its secret: exit %d, stderr %q; want exit 1 and %q", c.args, r.code, r.stderr, c.hint)
			}
		}
	}
}

func TestDestructiveNeedsYes(t *testing.T) {
	env := mockEnv(t)
	for _, c := range commands {
		if !c.destructive {
			continue
		}
		args := []string{c.resource, c.name}
		for range c.args {
			args = append(args, "x")
		}
		r := cli(t, env, "", args...)
		if r.code != exitUsage || !strings.Contains(r.stderr, "--yes") {
			t.Errorf("%s without --yes: exit %d, stderr %q", cliName(&c), r.code, r.stderr)
		}
	}
	r := cli(t, env, "", "buckets", "delete", "old-logs", "--yes")
	if r.code != exitOK || !strings.Contains(r.stdout, "Done") {
		t.Fatalf("with --yes: exit %d, stdout %q, stderr %q", r.code, r.stdout, r.stderr)
	}
}

func TestDryRunNeedsNoYes(t *testing.T) {
	r := cli(t, mockEnv(t), "", "buckets", "delete", "old-logs", "--dry-run", "--json")
	if r.code != exitOK {
		t.Fatalf("exit %d: %s", r.code, r.stderr)
	}
	var plan struct {
		DryRun    bool   `json:"dry_run"`
		Operation string `json:"operation"`
	}
	if err := json.Unmarshal([]byte(r.stdout), &plan); err != nil || !plan.DryRun || plan.Operation != "buckets.delete" {
		t.Fatalf("plan %q (%v)", r.stdout, err)
	}
}

func TestJSONOutput(t *testing.T) {
	env := mockEnv(t)
	r := cli(t, env, "", "buckets", "list", "--json", "--limit", "10")
	if r.code != exitOK {
		t.Fatalf("exit %d: %s", r.code, r.stderr)
	}
	var list struct {
		Data []struct {
			Name string `json:"name"`
		} `json:"data"`
	}
	if err := json.Unmarshal([]byte(r.stdout), &list); err != nil || len(list.Data) != 2 {
		t.Fatalf("stdout %q (%v)", r.stdout, err)
	}
	r = cli(t, env, `{"name":"backups"}`, "buckets", "create", "--body", "-", "--json")
	if r.code != exitOK || !strings.Contains(r.stdout, `"name": "backups"`) {
		t.Fatalf("create: exit %d, stdout %q, stderr %q", r.code, r.stdout, r.stderr)
	}
}

func TestTextOutput(t *testing.T) {
	env := mockEnv(t)
	r := cli(t, env, "", "buckets", "list")
	if r.code != exitOK || !strings.Contains(r.stdout, "NAME") || !strings.Contains(r.stdout, "photos") {
		t.Fatalf("list: exit %d, stdout %q", r.code, r.stdout)
	}
	r = cli(t, env, "", "buckets", "get", "backups")
	if r.code != exitOK || !strings.Contains(r.stdout, "object_count:") {
		t.Fatalf("get: exit %d, stdout %q", r.code, r.stdout)
	}
}

func TestAPIErrorExit1(t *testing.T) {
	env := mockEnv(t)
	r := cli(t, env, "", "buckets", "get", "Bad_Name")
	if r.code != exitAPI {
		t.Fatalf("exit %d, want 1", r.code)
	}
	for _, want := range []string{"validation_failed", "hint: ", "request_id: req_"} {
		if !strings.Contains(r.stderr, want) {
			t.Errorf("stderr lacks %q: %s", want, r.stderr)
		}
	}
	r = cli(t, env, "", "buckets", "create", "--body", `{"nmae":"x"}`)
	if r.code != exitAPI || !strings.Contains(r.stderr, "unknown_field") {
		t.Fatalf("unknown field: exit %d, stderr %q", r.code, r.stderr)
	}
}

func TestTokenIsNeverPrinted(t *testing.T) {
	env := mockEnv(t)
	env["KOFRA_API_TOKEN"] = "kofra_tok_expired"
	r := cli(t, env, "", "buckets", "list")
	if r.code != exitAPI || !strings.Contains(r.stderr, "token_expired") {
		t.Fatalf("exit %d, stderr %q", r.code, r.stderr)
	}
	if strings.Contains(r.stdout+r.stderr, "kofra_tok_expired") {
		t.Fatal("the token was printed")
	}
	r = cli(t, map[string]string{}, "", "buckets", "list")
	if r.code != exitUsage || !strings.Contains(r.stderr, "KOFRA_API_TOKEN") {
		t.Fatalf("no token: exit %d, stderr %q", r.code, r.stderr)
	}

	const secret = "kofra_tok_never_printed_1"
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	closed := "http://" + l.Addr().String()
	_ = l.Close()
	r = cli(t, map[string]string{"KOFRA_API_TOKEN": secret, "KOFRA_API_URL": closed}, "", "buckets", "list")
	if r.code != exitAPI || r.stderr == "" {
		t.Fatalf("network error: exit %d, stderr %q", r.code, r.stderr)
	}
	if strings.Contains(r.stdout+r.stderr, secret) {
		t.Fatal("the token was printed on a network error")
	}
	r = cli(t, map[string]string{"KOFRA_API_TOKEN": secret, "KOFRA_API_URL": "http://api.example.test"}, "", "buckets", "list")
	if r.code != exitUsage || !strings.Contains(r.stderr, "https") {
		t.Fatalf("bad base URL: exit %d, stderr %q", r.code, r.stderr)
	}
	if strings.Contains(r.stdout+r.stderr, secret) {
		t.Fatal("the token was printed on a bad base URL")
	}
}

func TestEmpty2xxIsDone(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.WriteHeader(http.StatusAccepted)
	}))
	defer srv.Close()
	env := map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": srv.URL}
	for _, args := range [][]string{{"account", "cancel-deletion"}, {"account", "cancel-deletion", "--json"}} {
		r := cli(t, env, "", args...)
		if r.code != exitOK {
			t.Fatalf("%v: exit %d, stderr %q", args, r.code, r.stderr)
		}
	}
	r := cli(t, env, "", "account", "cancel-deletion")
	if !strings.Contains(r.stdout, "Done") {
		t.Fatalf("stdout %q", r.stdout)
	}
}

func TestEmptyAndDotPathArgumentsExit2(t *testing.T) {
	env := map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": "http://127.0.0.1:9"}
	for _, bad := range []string{"", ".", ".."} {
		r := cli(t, env, "", "buckets", "get", bad)
		if r.code != exitUsage || !strings.Contains(r.stderr, "path argument") {
			t.Errorf("buckets get %q: exit %d, stderr %q", bad, r.code, r.stderr)
		}
	}
}

func TestFlagValues(t *testing.T) {
	env := map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": "http://127.0.0.1:9"}
	for _, args := range [][]string{
		{"buckets", "list", "--limit", "--json"},
		{"buckets", "list", "--cursor", "--"},
		{"buckets", "create", "--body", "--yes"},
	} {
		r := cli(t, env, "", args...)
		if r.code != exitUsage || !strings.Contains(r.stderr, "needs a value") {
			t.Errorf("kofra %s: exit %d, stderr %q", strings.Join(args, " "), r.code, r.stderr)
		}
	}
	r := cli(t, mockEnv(t), "", "buckets", "list", "--limit=1", "--json")
	if r.code != exitOK || !strings.Contains(r.stdout, `"data"`) {
		t.Fatalf("--limit=1: exit %d, stderr %q", r.code, r.stderr)
	}
}

type failingWriter struct{}

func (failingWriter) Write([]byte) (int, error) { return 0, errors.New("disk full") }

func TestOutputWriteErrorsExit1(t *testing.T) {
	env := mockEnv(t)
	for _, args := range [][]string{{"buckets", "list"}, {"buckets", "get", "backups"}, {"buckets", "list", "--json"}} {
		var errOut bytes.Buffer
		code := run(context.Background(), args, strings.NewReader(""), failingWriter{}, &errOut, func(k string) string { return env[k] })
		if code != exitAPI || !strings.Contains(errOut.String(), "disk full") {
			t.Errorf("%v: exit %d, stderr %q", args, code, errOut.String())
		}
	}
}

func TestInterruptStopsABodyRead(t *testing.T) {
	env := map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": "http://127.0.0.1:9"}
	stdin, w := io.Pipe()
	defer w.Close()
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan int, 1)
	go func() {
		var out, errOut bytes.Buffer
		done <- run(ctx, []string{"buckets", "create", "--body", "-"}, stdin, &out, &errOut, func(k string) string { return env[k] })
	}()
	time.Sleep(50 * time.Millisecond)
	cancel()
	select {
	case code := <-done:
		if code == exitOK {
			t.Fatal("an interrupted body read exited 0")
		}
	case <-time.After(2 * time.Second):
		t.Fatal("the body read ignored the interrupt")
	}
}

func TestObjectsListPrintsPrefixes(t *testing.T) {
	env := mockEnv(t)
	r := cli(t, env, "", "objects", "list", "backups", "--prefix", "2026/11/", "--delimiter", "/")
	if r.code != exitOK || !strings.Contains(r.stdout, "2026/11/19/db.tar.zst") || !strings.Contains(r.stdout, "prefix: 2026/11/19/logs/") {
		t.Fatalf("exit %d, stdout %q, stderr %q", r.code, r.stdout, r.stderr)
	}
	var out bytes.Buffer
	inv := &invocation{cmd: &command{summary: "List objects"}}
	body := []byte(`{"data":[],"prefixes":["photos/"],"next_cursor":null}`)
	if err := renderTo(&out, inv, body); err != nil {
		t.Fatal(err)
	}
	if got := out.String(); strings.Contains(got, "(none)") || !strings.Contains(got, "prefix: photos/") {
		t.Fatalf("prefixes-only page: %q", got)
	}
}

func TestTextOutputEscapesControlCharacters(t *testing.T) {
	var out bytes.Buffer
	inv := &invocation{cmd: &command{summary: "List objects"}}
	body := []byte(`{"data":[{"key":"a\u001b[2Jb\u009bc","size_bytes":1}],"prefixes":["d\rx/"],"next_cursor":null}`)
	if err := renderTo(&out, inv, body); err != nil {
		t.Fatal(err)
	}
	got := out.String()
	if strings.ContainsAny(got, "\x1b\r\u009b") {
		t.Fatalf("control characters reached the terminal: %q", got)
	}
	if !strings.Contains(got, `a\x1b[2Jb\u009bc`) || !strings.Contains(got, `prefix: d\x0dx/`) {
		t.Fatalf("escaped form missing: %q", got)
	}
}

type usageDay struct{ day, peak, uploaded string }

func (d usageDay) json() string {
	flag := func(name, value string) string {
		if value == "-" {
			return ""
		}
		return `,"` + name + `":` + value
	}
	return `{"day":"` + d.day + `","downloaded_bytes":7,"peak_stored_bytes":0` + flag("peak_stored_bytes_measured", d.peak) +
		`,"requests_approx":3,"status":"final","uploaded_bytes":0` + flag("uploaded_bytes_measured", d.uploaded) + `}`
}

func TestUsageDaysShowsMeasuredFlagsInAnyRowOrder(t *testing.T) {
	const (
		peakFlag     = "PEAK_STORED_BYTES_MEASURED"
		uploadedFlag = "UPLOADED_BYTES_MEASURED"
	)
	cases := []struct {
		name           string
		peak, uploaded bool
		days           []usageDay
	}{
		{"no day has a flag", false, false, []usageDay{{"2026-12-01", "-", "-"}, {"2026-12-02", "-", "-"}}},
		{"every day has both flags", true, true, []usageDay{{"2026-12-01", "false", "true"}, {"2026-12-02", "true", "false"}}},
		{"omitted, then false", true, true, []usageDay{{"2026-12-01", "-", "-"}, {"2026-12-02", "false", "false"}, {"2026-12-03", "false", "false"}}},
		{"omitted, true and false", true, true, []usageDay{{"2026-12-01", "-", "-"}, {"2026-12-02", "true", "false"}, {"2026-12-03", "false", "true"}}},
		{"each flag on its own day", true, true, []usageDay{{"2026-12-01", "false", "-"}, {"2026-12-02", "-", "-"}, {"2026-12-03", "-", "true"}}},
		{"only the peak flag", true, false, []usageDay{{"2026-12-01", "-", "-"}, {"2026-12-02", "false", "-"}}},
		{"only the uploaded flag", false, true, []usageDay{{"2026-12-01", "-", "-"}, {"2026-12-02", "-", "true"}}},
	}
	for _, c := range cases {
		for _, order := range []string{"oldest first", "newest first"} {
			t.Run(c.name+", "+order, func(t *testing.T) {
				days := slices.Clone(c.days)
				if order == "newest first" {
					slices.Reverse(days)
				}
				row := func(day, down, peak, peakMeasured, requests, status, uploaded, uploadedMeasured string) string {
					cells := []string{day, down, peak}
					if c.peak {
						cells = append(cells, peakMeasured)
					}
					cells = append(cells, requests, status, uploaded)
					if c.uploaded {
						cells = append(cells, uploadedMeasured)
					}
					return strings.Join(cells, " ")
				}
				want := []string{row("DAY", "DOWNLOADED_BYTES", "PEAK_STORED_BYTES", peakFlag, "REQUESTS_APPROX", "STATUS", "UPLOADED_BYTES", uploadedFlag)}
				var rows []string
				for _, d := range days {
					rows = append(rows, d.json())
					want = append(want, row(d.day, "7", "0", d.peak, "3", "final", "0", d.uploaded))
				}
				page := `{"data":[` + strings.Join(rows, ",") + `],"next_cursor":null}`
				srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
					w.Header().Set("Content-Type", "application/json")
					_, _ = io.WriteString(w, page)
				}))
				defer srv.Close()
				env := map[string]string{"KOFRA_API_TOKEN": "kofra_tok_test_1", "KOFRA_API_URL": srv.URL}

				r := cli(t, env, "", "usage", "days")
				var got []string
				for line := range strings.Lines(r.stdout) {
					got = append(got, strings.Join(strings.Fields(line), " "))
				}
				if r.code != exitOK || !slices.Equal(got, want) {
					t.Errorf("table: exit %d, stderr %q\n got %q\nwant %q", r.code, r.stderr, got, want)
				}

				r = cli(t, env, "", "usage", "days", "--json")
				var compact bytes.Buffer
				if err := json.Compact(&compact, []byte(r.stdout)); r.code != exitOK || err != nil || compact.String() != page {
					t.Errorf("--json: exit %d, decode error %v\n got %s\nwant %s", r.code, err, compact.String(), page)
				}
			})
		}
	}
}

func TestTableLeavesOutNestedFields(t *testing.T) {
	var out bytes.Buffer
	body := []byte(`{"data":[{"id":"a","tags":["x"]},{"id":"b","note":"n","tags":null,"owner":{"id":"o"}}],"next_cursor":null}`)
	if err := renderTo(&out, &invocation{cmd: &command{}}, body); err != nil {
		t.Fatal(err)
	}
	if got, want := out.String(), "ID  NOTE\na   -\nb   n\n"; got != want {
		t.Fatalf("got %q, want %q", got, want)
	}
}
