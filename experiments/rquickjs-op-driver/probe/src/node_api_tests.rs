use crate::test_support::{TestEnv, vfs_from_sources};

#[tokio::test(flavor = "current_thread")]
async fn node_api_virtual_fs_buffer_crypto_os_and_url() {
    let files = vfs_from_sources(&[
        ("/app/hello.txt", "hello virtual world"),
        ("/app/dir/nested.txt", "nested"),
        ("/app/package.json", r#"{"type":"module"}"#),
    ]);
    let env = TestEnv::new(files, true);
    env.eval(
        r##"
        const check = (label, actual, expected) => {
          if (actual !== expected) throw new Error(`${label}: ${actual} !== ${expected}`);
        };

        const req = globalThis.__thinpack_require__;
        const fs = req("node:fs");
        check("fs read", fs.readFileSync("/app/hello.txt", "utf8"), "hello virtual world");
        const stats = fs.statSync("/app/hello.txt");
        check("fs stat file", stats.isFile(), true);
        check("fs stat size", stats.size, 19);
        check("fs stat dir", fs.statSync("/app").isDirectory(), true);
        let missing = null;
        try {
          fs.readFileSync("/app/absent.txt", "utf8");
        } catch (error) {
          missing = [error.name, error.code, error.errno, error.syscall];
        }
        check("fs missing name", missing[0], "Error");
        check("fs missing code", missing[1], "ENOENT");
        check("fs missing errno", missing[2], -2);
        check("fs missing syscall", missing[3], "open");
        let readonly = null;
        try {
          fs.writeFileSync("/app/new.txt", "x");
        } catch (error) {
          readonly = [error.code, error.errno];
        }
        check("fs readonly code", readonly[0], "EROFS");
        check("fs readonly errno", readonly[1], -30);

        const buffer = Buffer.from("héllo", "utf8");
        check("buffer hex", buffer.toString("hex"), "68c3a96c6c6f");
        check("buffer utf8", buffer.toString("utf8"), "héllo");
        check("buffer byteLength", Buffer.byteLength("héllo", "utf8"), 6);
        check(
          "buffer subarray",
          Buffer.from("abcdef").subarray(1, 4).toString("utf8"),
          "bcd",
        );
        check(
          "buffer concat",
          Buffer.concat([Buffer.from("ab"), Buffer.from("cd")]).toString("utf8"),
          "abcd",
        );

        const crypto = req("node:crypto");
        check(
          "sha256",
          crypto.createHash("sha256").update("hello").digest("hex"),
          "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        );
        check(
          "sha1",
          crypto.createHash("sha1").update("hello").digest("hex"),
          "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d",
        );
        check(
          "md5",
          crypto.createHash("md5").update("hello").digest("hex"),
          "5d41402abc4b2a76b9719d911017c592",
        );

        const os = req("node:os");
        const cpus = os.cpus();
        check("os platform", os.platform(), process.platform);
        check("os arch", os.arch(), process.arch);
        check("os type", os.type(), "Linux");
        check("os EOL", os.EOL, "\n");
        check("os totalmem", os.totalmem() > 0, true);
        check("os freemem", os.freemem() > 0, true);
        check("os uptime", os.uptime() >= 0, true);
        check("os cpus array", Array.isArray(cpus) && cpus.length > 0, true);
        check("os cpu model", typeof cpus[0].model, "string");
        check("os cpu speed", typeof cpus[0].speed, "number");
        check("os homedir", typeof os.homedir(), "string");
        check("os tmpdir", typeof os.tmpdir(), "string");
        check("os parallelism", os.availableParallelism() > 0, true);
        const endianness = os.endianness();
        check("os endianness", endianness === "LE" || endianness === "BE", true);
        check("os loadavg", os.loadavg().length, 3);

        const url = req("node:url");
        const parsed = new url.URL(
          "https://user:pass@example.com:8080/a/b?x=1&y=two#frag",
        );
        check("url href", parsed.href, "https://user:pass@example.com:8080/a/b?x=1&y=two#frag");
        check("url protocol", parsed.protocol, "https:");
        check("url hostname", parsed.hostname, "example.com");
        check("url port", parsed.port, "8080");
        check("url pathname", parsed.pathname, "/a/b");
        check("url search", parsed.search, "?x=1&y=two");
        check("url hash", parsed.hash, "#frag");
        check("url origin", parsed.origin, "https://example.com:8080");
        const params = new url.URLSearchParams("a=1&b=hello+world");
        check("params a", params.get("a"), "1");
        check("params b", params.get("b"), "hello world");
        check("params string", params.toString(), "a=1&b=hello+world");
        check("pathToFileURL", url.pathToFileURL("/app/hello.txt").href, "file:///app/hello.txt");
        check(
          "fileURLToPath",
          url.fileURLToPath("file:///app/dir/nested.txt"),
          "/app/dir/nested.txt",
        );
        check("domainToASCII", url.domainToASCII("bücher.example"), "xn--bcher-kva.example");

        globalThis.fsAsync = { pending: true };
        Promise.all([
          req("node:fs/promises").readFile("/app/hello.txt", "utf8"),
          req("node:fs/promises").stat("/app/hello.txt"),
        ]).then(
          ([text, asyncStats]) => {
            globalThis.fsAsync = {
              pending: false,
              text,
              size: asyncStats.size,
              isFile: asyncStats.isFile(),
            };
          },
          (error) => {
            globalThis.fsAsync = {
              pending: false,
              error: [error?.name, error?.code, String(error?.message)],
            };
          },
        );
        "##,
    );
    env.settle_ops().await;
    env.eval(
        r#"
        {
          const check = (label, actual, expected) => {
            if (actual !== expected) throw new Error(`${label}: ${actual} !== ${expected}`);
          };
          const result = globalThis.fsAsync;
          if (result.pending) throw new Error("async fs did not settle");
          if (result.error) throw new Error("async fs failed: " + result.error.join(":"));
          check("fs async text", result.text, "hello virtual world");
          check("fs async size", result.size, 19);
          check("fs async isFile", result.isFile, true);
        }
        "#,
    );
}
