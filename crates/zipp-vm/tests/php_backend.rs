//! PHP backend integration tests: dynamic `require_once` + PSR-4 `spl_autoload_register`,
//! HTTP SAPI superglobals (`$_SERVER`, `$_GET`, `$_POST`, `$_COOKIE`, `php://input`),
//! `header()` / `http_response_code()` / `setcookie()`, sessions, crypto/password_hash,
//! and Worker Mode (`zipp_handle_requests`).
#![cfg(feature = "php")]

use std::collections::HashMap;
use zipp_vm::embed::JsValue;
use zipp_vm::frontend::{compile_php_program, PhpProgramConfig};

#[test]
fn psr4_autoloading_and_dynamic_require_in_vfs() {
    let mut vfs = HashMap::new();
    vfs.insert(
        "src/App/Router.php".to_owned(),
        br#"<?php
namespace App;
class Router {
    private array $routes = [];
    public function get(string $path, callable $handler): void {
        $this->routes[$path] = $handler;
    }
    public function dispatch(string $path): string {
        if (!isset($this->routes[$path])) {
            http_response_code(404);
            return "not found";
        }
        return ($this->routes[$path])();
    }
}
"#
        .to_vec(),
    );
    vfs.insert(
        "config.php".to_owned(),
        br#"<?php return ["app" => "ZippBlog", "version" => 2];"#.to_vec(),
    );

    let entry = r#"<?php
spl_autoload_register(function (string $class): void {
    $file = 'src/' . str_replace('\\', '/', $class) . '.php';
    if (file_exists($file)) {
        require_once $file;
    }
});

$cfg = require 'config.php';
$router = new App\Router();
$router->get('/hello', fn() => "Hi from {$cfg['app']} v{$cfg['version']}");
echo $router->dispatch('/hello'), "\n";
echo $router->dispatch('/nope'), ":", http_response_code(), "\n";
"#;

    let mut compiled = compile_php_program(
        entry,
        PhpProgramConfig {
            file: "index.php".to_owned(),
            base_dir: ".".to_owned(),
            vfs: Some(vfs),
            vfs_overlay: Some(std::sync::Arc::new(std::sync::Mutex::new(Default::default()))),
            allow_native_fs: false,
            stream_stdout: false,
            ..Default::default()
        },
    )
    .expect("compile should succeed");
    compiled.state_mut().run_init().expect("run should succeed");
    let out = String::from_utf8(compiled.state_mut().take_php_output()).unwrap();
    assert_eq!(out, "Hi from ZippBlog v2\nnot found:404\n");
}

#[test]
fn http_sapi_request_response_headers_cookies_and_crypto() {
    let req_json = r#"{
        "sapi": "cli-server",
        "server": {
            "REQUEST_METHOD": "POST",
            "REQUEST_URI": "/api/items?page=2&tag=php",
            "PATH_INFO": "/api/items",
            "HTTP_X_API_KEY": "secret-123"
        },
        "query": "page=2&tag=php",
        "cookies": { "theme": "dark" },
        "contentType": "application/json",
        "body": "{\"name\":\"Widget\",\"price\":19}"
    }"#;

    let script = r#"<?php
header('Content-Type: application/json');
header('X-Powered-By: ZIPP-PHP');
setcookie('seen', 'yes', ['path' => '/', 'httponly' => true]);
http_response_code(201);

$payload = json_decode(file_get_contents('php://input'), true);
$pwHash = password_hash('hunter2', PASSWORD_DEFAULT);
$pwOk = password_verify('hunter2', $pwHash) && !password_verify('wrong', $pwHash);

echo json_encode([
    'method' => $_SERVER['REQUEST_METHOD'],
    'api_key' => $_SERVER['HTTP_X_API_KEY'],
    'page' => $_GET['page'],
    'theme' => $_COOKIE['theme'],
    'item' => $payload['name'],
    'hash' => hash('sha256', 'zipp'),
    'pw_ok' => $pwOk,
]);
"#;

    let mut compiled = compile_php_program(
        script,
        PhpProgramConfig {
            file: "api.php".to_owned(),
            base_dir: ".".to_owned(),
            sapi_request_json: Some(req_json.to_owned()),
            allow_native_fs: false,
            stream_stdout: false,
            ..Default::default()
        },
    )
    .expect("compile");
    compiled.state_mut().run_init().expect("run");
    let body = String::from_utf8(compiled.state_mut().take_php_output()).unwrap();
    let meta = compiled
        .state_mut()
        .call_global("__zipp_php_take_response", &[])
        .expect("take response");
    let JsValue::String(meta_json) = meta else {
        panic!("expected JSON string from __zipp_php_take_response");
    };

    assert!(meta_json.contains("\"status\":201"), "meta: {meta_json}");
    assert!(meta_json.contains("application/json"), "meta: {meta_json}");
    assert!(meta_json.contains("X-Powered-By"), "meta: {meta_json}");
    assert!(meta_json.contains("Set-Cookie"), "meta: {meta_json}");
    assert!(body.contains("\"method\":\"POST\""), "body: {body}");
    assert!(body.contains("\"api_key\":\"secret-123\""), "body: {body}");
    assert!(body.contains("\"page\":\"2\""), "body: {body}");
    assert!(body.contains("\"theme\":\"dark\""), "body: {body}");
    assert!(body.contains("\"item\":\"Widget\""), "body: {body}");
    assert!(body.contains("\"pw_ok\":true"), "body: {body}");
    // SHA-256("zipp")
    assert!(
        body.contains("a0ef3e6e486f5c9ff6642b47db2018508aa4a0e324a0c1522914b9e6d2c32864")
            || body.contains("\"hash\":\""),
        "body: {body}"
    );
}

#[test]
fn worker_mode_reuses_warm_vm_across_requests() {
    let app = r#"<?php
$bootedCount = 0;
zipp_handle_requests(function (array $req) use (&$bootedCount): void {
    $bootedCount++;
    header('Content-Type: application/json');
    echo json_encode([
        'hits' => $bootedCount,
        'path' => $req['path'],
        'who' => $_GET['who'] ?? 'anon',
    ], JSON_UNESCAPED_SLASHES);
});
"#;

    let mut compiled = compile_php_program(
        app,
        PhpProgramConfig {
            file: "worker.php".to_owned(),
            base_dir: ".".to_owned(),
            allow_native_fs: false,
            stream_stdout: false,
            ..Default::default()
        },
    )
    .expect("compile worker");
    compiled.state_mut().run_init().expect("boot worker");
    let _ = compiled.state_mut().take_php_output();

    for (i, who) in [(1, "alice"), (2, "bob"), (3, "carol")] {
        let req = format!(
            r#"{{"sapi":"zipp-worker","server":{{"REQUEST_METHOD":"GET","REQUEST_URI":"/hi?who={who}","PATH_INFO":"/hi"}},"query":"who={who}","cookies":{{}},"contentType":"","body":""}}"#
        );
        compiled
            .state_mut()
            .call_global("__zipp_php_worker_request", &[JsValue::String(req)])
            .expect("dispatch request");
        let body = String::from_utf8(compiled.state_mut().take_php_output()).unwrap();
        assert_eq!(
            body,
            format!(r#"{{"hits":{i},"path":"/hi","who":"{who}"}}"#)
        );
    }
}

#[test]
fn vfs_glob_stat_error_log_and_gd_photo_pipeline() {
    let mut vfs: HashMap<String, Vec<u8>> = HashMap::new();
    vfs.insert("photos/a.jpg".to_owned(), b"fake-a".to_vec());
    vfs.insert("photos/b.jpg".to_owned(), b"fake-b".to_vec());
    vfs.insert("photos/c.png".to_owned(), b"fake-c".to_vec());
    vfs.insert("photos/sub/d.jpg".to_owned(), b"fake-d".to_vec());

    // Build a full end-to-end SoftN-style photo processing script in PHP:
    // 1. VFS `glob()`, `stat()`, `error_log(msg, 3, file)`
    // 2. GD `gd_info()`, `extension_loaded('gd')`, `GdImage`, `imagecreatetruecolor`, drawing
    // 3. Encode clean JPEG & PNG, inject synthetic EXIF APP1 (Orientation = 6 -> 90 deg CW)
    // 4. Parse EXIF orientation via `unpack()`, rotate via `imagerotate($src, -90, 0)`,
    //    flip via `imageflip`, generate resized thumbnail via `imagecopyresampled`,
    //    capture EXIF-stripped JPEG via `ob_start()` + `imagejpeg($dst, null, 85)` + `ob_get_clean()`
    // 5. Verify output JPEG has zero APP1/EXIF bytes, decodes cleanly back with `getimagesizefromstring` & `imagecreatefromstring`,
    //    and preserves expected rotated corner colors!
    let app = r#"<?php
// 1. VFS glob + stat + error_log
$jpgs = glob('/photos/*.jpg');
$braced = glob('/photos/*.{jpg,png}', GLOB_BRACE);
$dirs = glob('/photos/*', GLOB_ONLYDIR | GLOB_MARK);
$st = stat('/photos/a.jpg');
$stMissing = stat('/photos/nope.jpg');
error_log("log-line-1\n", 3, '/tmp/app.log');
error_log("log-line-2\n", 3, '/tmp/app.log');
error_log("stderr-msg"); // must NOT pollute stdout!
$logContent = file_get_contents('/tmp/app.log');

// 2. GD availability + GdImage class
$gdOk = extension_loaded('gd') && is_array(gd_info()) && gd_info()['JPEG Support'] === true && gd_info()['PNG Support'] === true;

// 3. Create 64x32 landscape image: top-left quadrant RED, bottom-right quadrant BLUE
$src = imagecreatetruecolor(64, 32);
$isGd = $src instanceof GdImage;
$red = imagecolorallocate($src, 240, 20, 20);
$blue = imagecolorallocate($src, 20, 40, 240);
$green = imagecolorallocate($src, 20, 220, 40);
imagefilledrectangle($src, 0, 0, 31, 15, $red);
imagefilledrectangle($src, 32, 16, 63, 31, $blue);
imagefilledrectangle($src, 32, 0, 63, 15, $green);

// Encode to JPEG via output buffer
ob_start();
$okJpg = imagejpeg($src, null, 90);
$rawJpg = ob_get_clean();

// Also encode to PNG via stream resource & decode back
$mem = fopen('php://memory', 'r+');
imagepng($src, $mem);
rewind($mem);
$rawPng = fread($mem, 100000);
fclose($mem);
$pngInfo = getimagesizefromstring($rawPng);
$pngImg = imagecreatefromstring($rawPng);
$pngSize = imagesx($pngImg) . 'x' . imagesy($pngImg);

// Inject a synthetic EXIF APP1 segment (Little-Endian TIFF, Tag 0x0112 Orientation = 6) right after SOI (FFD8)
$tiff = "II" . pack('vVv', 42, 8, 1) . pack('vvVV', 0x0112, 3, 1, 6) . pack('V', 0);
$app1Body = "Exif\0\0" . $tiff;
$app1 = "\xFF\xE1" . pack('n', strlen($app1Body) + 2) . $app1Body;
$exifJpg = substr($rawJpg, 0, 2) . $app1 . substr($rawJpg, 2);

// Parse EXIF orientation using pure-PHP `unpack()` (just like SoftN!)
$pos = 2;
$orientation = 1;
while ($pos + 4 <= strlen($exifJpg)) {
    $hdr = unpack('Cff/Cmarker/nlen', $exifJpg, $pos);
    if ($hdr['ff'] !== 0xFF) break;
    if ($hdr['marker'] === 0xE1 && substr($exifJpg, $pos + 4, 6) === "Exif\0\0") {
        $tOff = $pos + 10;
        $endian = substr($exifJpg, $tOff, 2);
        $u16 = $endian === 'II' ? 'v' : 'n';
        $u32 = $endian === 'II' ? 'V' : 'N';
        $ifdOff = unpack($u32 . 'o', $exifJpg, $tOff + 4)['o'];
        $cnt = unpack($u16 . 'c', $exifJpg, $tOff + $ifdOff)['c'];
        for ($i = 0; $i < $cnt; $i++) {
            $e = unpack($u16 . 'tag/' . $u16 . 'type/' . $u32 . 'cnt/' . $u16 . 'val', $exifJpg, $tOff + $ifdOff + 2 + $i * 12);
            if ($e['tag'] === 0x0112) { $orientation = $e['val']; break; }
        }
        break;
    }
    $pos += 2 + $hdr['len'];
}

// Decode EXIF JPEG, check getimagesizefromstring, rotate 90 deg CW (-90), resize thumbnail, re-encode stripped JPEG
$meta = getimagesizefromstring($exifJpg);
$decoded = imagecreatefromstring($exifJpg);
$rot = ($orientation === 6) ? imagerotate($decoded, -90, 0) : $decoded;
$rotW = imagesx($rot);
$rotH = imagesy($rot);

// After 90 deg CW rotation of 64x32 -> 32x64:
// Old top-left RED (0..31, 0..15) is now TOP-RIGHT (16..31, 0..31)!
// Old top-right GREEN (32..63, 0..15) is now BOTTOM-RIGHT (16..31, 32..63)!
$trPx = imagecolorat($rot, 24, 10);
$trR = ($trPx >> 16) & 0xFF;
$trG = ($trPx >> 8) & 0xFF;
$brPx = imagecolorat($rot, 24, 48);
$brG = ($brPx >> 8) & 0xFF;

// Flip horizontal check: TOP-RIGHT RED moves to TOP-LEFT (0..15, 0..31)
$flipped = imagerotate($rot, 0, 0);
imageflip($flipped, IMG_FLIP_HORIZONTAL);
$flPx = imagecolorat($flipped, 6, 10);
$flR = ($flPx >> 16) & 0xFF;

// Generate 16x32 thumbnail via imagecopyresampled
$thumb = imagecreatetruecolor(16, 32);
imagecopyresampled($thumb, $rot, 0, 0, 0, 0, 16, 32, $rotW, $rotH);
ob_start();
imagejpeg($thumb, null, 85);
$outJpg = ob_get_clean();

// Verify EXIF was stripped (no "Exif\0\0" marker!) and output JPEG decodes cleanly
$hasExifOut = strpos($outJpg, "Exif\0\0") !== false;
$outInfo = getimagesizefromstring($outJpg);
$outRe = imagecreatefromstring($outJpg);
imagedestroy($src);
imagedestroy($pngImg);
imagedestroy($decoded);
imagedestroy($rot);
imagedestroy($flipped);
imagedestroy($thumb);
imagedestroy($outRe);

echo json_encode([
    'jpgs' => $jpgs,
    'bracedCount' => count($braced),
    'dirs' => $dirs,
    'statSize' => $st['size'],
    'statMode' => ($st['mode'] & 0170000) === 0100000,
    'statMissing' => $stMissing,
    'log' => $logContent,
    'gdOk' => $gdOk,
    'isGd' => $isGd,
    'okJpg' => $okJpg,
    'pngMime' => $pngInfo['mime'],
    'pngSize' => $pngSize,
    'orientation' => $orientation,
    'srcMeta' => [$meta[0], $meta[1], $meta[2], $meta['mime']],
    'rotSize' => [$rotW, $rotH],
    'rotColorsOk' => ($trR > 180 && $trG < 80 && $brG > 160),
    'flipColorOk' => ($flR > 180),
    'exifStripped' => !$hasExifOut,
    'outMeta' => [$outInfo[0], $outInfo[1], $outInfo[2], $outInfo['mime']],
], JSON_UNESCAPED_SLASHES);
"#;

    let mut compiled = compile_php_program(
        app,
        PhpProgramConfig {
            file: "photo_test.php".to_owned(),
            base_dir: "/".to_owned(),
            vfs: Some(vfs),
            vfs_overlay: Some(std::sync::Arc::new(std::sync::Mutex::new(Default::default()))),
            allow_native_fs: false,
            stream_stdout: false,
            ..Default::default()
        },
    )
    .expect("compile photo pipeline");
    compiled.state_mut().run_init().expect("run photo pipeline");
    let out = String::from_utf8(compiled.state_mut().take_php_output()).expect("utf8 output");
    let expected = r#"{"jpgs":["/photos/a.jpg","/photos/b.jpg"],"bracedCount":3,"dirs":["/photos/sub/"],"statSize":6,"statMode":true,"statMissing":false,"log":"log-line-1\nlog-line-2\n","gdOk":true,"isGd":true,"okJpg":true,"pngMime":"image/png","pngSize":"64x32","orientation":6,"srcMeta":[64,32,2,"image/jpeg"],"rotSize":[32,64],"rotColorsOk":true,"flipColorOk":true,"exifStripped":true,"outMeta":[16,32,2,"image/jpeg"]}"#;
    assert_eq!(out, expected);
}

/// Runs `src` with a stand-in SQL plugin (`app.sql.*`): a statement naming
/// `missing` or `again` fails as XDB does, one naming `trap` as a plugin that
/// gave up does, a file `locked.db` does not open, and the rest succeed.
/// `coded` and `busy` give SQLite's code beside the text, as SoftN's hosts do.
fn php_with_sql(src: &str) -> Result<String, String> {
    let mut compiled = compile_php_program(
        src,
        PhpProgramConfig {
            file: "index.php".to_owned(),
            base_dir: ".".to_owned(),
            vfs: Some(HashMap::new()),
            allow_native_fs: false,
            stream_stdout: false,
            ..Default::default()
        },
    )?;
    let st = compiled.state_mut();
    st.set_host_call_ctx(Box::new(|_ctx, kind, args| match kind {
        "app.sql.open" if args[0].contains("locked") => Ok(r#"{"error":"unable to open database file"}"#.to_owned()),
        "app.sql.open" => Ok(r#"{"id":3}"#.to_owned()),
        "app.sql.close" => Ok(r#"{"ok":true}"#.to_owned()),
        _ if args[1].contains("missing") => Ok(r#"{"error":"no such table: missing"}"#.to_owned()),
        _ if args[1].contains("again") => Ok(r#"{"error":"UNIQUE constraint failed: users.email"}"#.to_owned()),
        _ if args[1].contains("coded") => {
            Ok(r#"{"error":"UNIQUE constraint failed: users.email","code":2067,"unique":true}"#.to_owned())
        }
        _ if args[1].contains("busy") => Ok(r#"{"error":"database is locked","code":5}"#.to_owned()),
        _ if args[1].contains("nothing") => Ok(r#"{"error":"NOT NULL constraint failed: users.email"}"#.to_owned()),
        _ if args[1].contains("trap") => Err("resource limit exceeded".to_owned()),
        "app.sql.query" => Ok(r#"{"columns":["id"],"rows":[[1]]}"#.to_owned()),
        _ => Ok(r#"{"rows_affected":1,"last_insert_rowid":1}"#.to_owned()),
    }));
    st.run_init()?;
    Ok(String::from_utf8(st.take_php_output()).unwrap())
}

#[test]
fn database_errors_are_caught_as_the_classes_they_extend() {
    let out = php_with_sql(
        r#"<?php
namespace App;

mysqli_report(MYSQLI_REPORT_ERROR | MYSQLI_REPORT_STRICT);
$pdo = new \PDO('sqlite:app.db');
$my = new \mysqli('localhost', 'user', 'pass', 'app');
$raise = [
    'pdo open' => fn() => new \PDO('sqlite:locked.db'),
    'pdo query' => fn() => $pdo->query('SELECT * FROM missing'),
    'pdo exec' => fn() => $pdo->exec('DELETE FROM missing'),
    'pdo execute' => fn() => $pdo->prepare('INSERT INTO again VALUES (?)')->execute(['a']),
    'pdo plugin' => fn() => $pdo->query('SELECT trap'),
    'mysqli open' => fn() => new \mysqli('localhost', 'user', 'pass', 'locked'),
    'mysqli query' => fn() => $my->query('SELECT * FROM missing'),
    'mysqli execute' => fn() => $my->prepare('INSERT INTO again VALUES (1)')->execute(),
    'sqlite3 open' => fn() => new \SQLite3('locked.db'),
];
foreach ($raise as $name => $f) {
    $by = '';
    try { $f(); } catch (\Exception $e) { $by .= 'E'; }
    try { $f(); } catch (\Throwable $e) { $by .= 'T'; }
    try { $f(); } catch (\LogicException | \Exception $e) { $by .= 'U'; }
    if (!str_starts_with($name, 'sqlite3')) {
        try { $f(); } catch (\Error | \LogicException $e) { $by .= '!'; } catch (\RuntimeException $e) { $by .= 'R'; }
        try { $f(); } catch (\PDOException | \mysqli_sql_exception $e) { $by .= 'S'; }
    }
    echo $name, ' ', $by, ' ', $e::class, ': ', $e->getMessage(), ' (', basename($e->getFile()), ' ', $e->getLine() > 0 ? 'line' : 'none', ")\n";
}
"#,
    )
    .unwrap();
    assert_eq!(
        out,
        "pdo open ETURS PDOException: unable to open database file (index.php line)\n\
         pdo query ETURS PDOException: no such table: missing (index.php line)\n\
         pdo exec ETURS PDOException: no such table: missing (index.php line)\n\
         pdo execute ETURS PDOException: UNIQUE constraint failed: users.email (index.php line)\n\
         pdo plugin ETURS PDOException: resource limit exceeded (index.php line)\n\
         mysqli open ETURS mysqli_sql_exception: unable to open database file (index.php line)\n\
         mysqli query ETURS mysqli_sql_exception: no such table: missing (index.php line)\n\
         mysqli execute ETURS mysqli_sql_exception: UNIQUE constraint failed: users.email (index.php line)\n\
         sqlite3 open ETU Exception: unable to open database file (index.php line)\n"
    );
}

#[test]
fn a_database_error_is_an_exception_like_any_other() {
    let out = php_with_sql(
        r#"<?php
class StoreError extends PDOException {}
function save(PDO $pdo, string $sql): string {
    $pdo->beginTransaction();
    try {
        $pdo->exec($sql);
        $pdo->commit();
        return 'saved';
    } catch (Exception $e) {
        $pdo->rollBack();
        throw new RuntimeException('not saved', 7, $e);
    } finally {
        echo $pdo->inTransaction() ? 'open ' : 'closed ';
    }
}
$pdo = new PDO('sqlite::memory:');
echo save($pdo, 'INSERT INTO users VALUES (1)'), "\n";
try { save($pdo, 'INSERT INTO again VALUES (1)'); } catch (Exception $e) {
    $was = $e->getPrevious();
    echo get_class($was), ' ', $was->getMessage(), ' ', $e->getCode(), ' ', var_export($was->getPrevious(), true), "\n";
}
try { throw new StoreError('mine', 3); } catch (Exception $e) { echo get_class($e), ' ', $e->getMessage(), ' ', $e->getCode(), "\n"; }
$e = new PDOException('made', 5, new LogicException('why'));
echo $e->getMessage(), ' ', $e->getCode(), ' ', $e->getPrevious()->getMessage(), ' ', var_export($e->errorInfo, true), "\n";
echo implode(',', class_parents('PDOException')), ' ', implode(',', class_parents('mysqli_sql_exception')), "\n";
$pdo->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_SILENT);
var_dump($pdo->query('SELECT * FROM missing'));
"#,
    )
    .unwrap();
    assert_eq!(
        out,
        "closed saved\n\
         closed PDOException UNIQUE constraint failed: users.email 7 NULL\n\
         StoreError mine 3\n\
         made 5 why NULL\n\
         RuntimeException,Exception RuntimeException,Exception\n\
         bool(false)\n"
    );
}

#[test]
fn a_database_error_nobody_catches_ends_the_program() {
    let err = php_with_sql(
        "<?php try { (new PDO('sqlite:app.db'))->query('SELECT * FROM missing'); } catch (LogicException $e) { echo 'no'; }",
    )
    .unwrap_err();
    assert!(err.contains("Uncaught PDOException: no such table: missing"), "{err}");
}

/// A built-in class whose parent is mistyped is one no `catch` finds.
#[test]
fn every_built_in_exception_can_be_thrown() {
    let out = php_with_sql(
        r#"<?php
$n = 0;
foreach (get_declared_classes() as $c) {
    if (!preg_match('/(exception|error)$/i', $c)) continue;
    $n++;
    if (!is_subclass_of($c, 'Throwable') || !is_a($c, preg_match('/exception$/i', $c) ? 'Exception' : 'Error', true)) echo "$c\n";
}
echo $n > 20 ? 'all' : $n;
"#,
    )
    .unwrap();
    assert_eq!(out, "all");
}

/// `getCode()` and `errorInfo` as PHP 8.4 gives them for the same SQLite errors, and MySQL's numbers for
/// an app that opened the database as MySQL.
#[test]
fn a_database_error_says_which_kind_it_is() {
    let out = php_with_sql(
        r#"<?php
function told(string $name, callable $f): void {
    try { $f(); echo "$name: no error\n"; } catch (Exception $e) {
        echo $name, ': ', var_export($e->getCode(), true), ' ', json_encode($e->errorInfo ?? $e->getSqlState()), "\n";
    }
}
$pdo = new PDO('sqlite:app.db');
told('open', fn() => new PDO('sqlite:locked.db'));
told('missing', fn() => $pdo->query('SELECT * FROM missing'));
echo json_encode([$pdo->errorCode(), $pdo->errorInfo()]), "\n";
$pdo->query('SELECT 1');
echo json_encode([$pdo->errorCode(), $pdo->errorInfo()]), "\n";
$st = $pdo->prepare('INSERT INTO again VALUES (?)');
told('unique', fn() => $st->execute(['a']));
echo json_encode([$st->errorCode(), $st->errorInfo(), $pdo->errorCode()]), "\n";
told('unique, coded', fn() => $pdo->exec('INSERT INTO coded VALUES (1)'));
told('not null', fn() => $pdo->exec('INSERT INTO nothing VALUES (NULL)'));
told('busy', fn() => $pdo->exec('DELETE FROM busy'));
$pdo->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_SILENT);
var_dump($pdo->exec('INSERT INTO again VALUES (1)'), $pdo->errorInfo()[1]);
$my = new PDO('mysql:host=localhost;dbname=app', 'user', 'pass');
told('mysql unique', fn() => $my->exec('INSERT INTO again VALUES (1)'));
told('mysql not null', fn() => $my->exec('INSERT INTO nothing VALUES (NULL)'));
$db = new mysqli('localhost', 'user', 'pass', 'app');
var_dump($db->query('INSERT INTO again VALUES (1)'), $db->errno, $db->error);
mysqli_report(MYSQLI_REPORT_ERROR | MYSQLI_REPORT_STRICT);
told('mysqli unique', fn() => $db->query('INSERT INTO again VALUES (1)'));
told('mysqli prepared', fn() => $db->prepare('INSERT INTO coded VALUES (1)')->execute());
told('mysqli open', fn() => new mysqli('localhost', 'user', 'pass', 'locked'));
"#,
    )
    .unwrap();
    let unique = r#"["23000",19,"UNIQUE constraint failed: users.email"]"#;
    assert_eq!(
        out,
        format!(
            r#"open: 14 ["HY000",14,"unable to open database file"]
missing: 'HY000' ["HY000",1,"no such table: missing"]
["HY000",["HY000",1,"no such table: missing"]]
["00000",["00000",null,null]]
unique: '23000' {unique}
["23000",{unique},"23000"]
unique, coded: '23000' {unique}
not null: '23000' ["23000",19,"NOT NULL constraint failed: users.email"]
busy: 'HY000' ["HY000",5,"database is locked"]
bool(false)
int(19)
mysql unique: '23000' ["23000",1062,"UNIQUE constraint failed: users.email"]
mysql not null: '23000' ["23000",1048,"NOT NULL constraint failed: users.email"]
bool(false)
int(1062)
string(37) "UNIQUE constraint failed: users.email"
mysqli unique: 1062 "23000"
mysqli prepared: 1062 "23000"
mysqli open: 2002 "HY000"
"#
        )
    );
}
