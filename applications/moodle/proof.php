<?php
// Over HTTP, as a person would: sign in with the given password, then open a course and a file of it.
// The course is made with Moodle's own functions, by the administrator.
$jar = tempnam(sys_get_temp_dir(), 'proof');
$call = function (string $path, ?array $post = null) use ($jar): array {
    $c = curl_init("http://shop.test/$path");
    curl_setopt_array($c, [CURLOPT_RETURNTRANSFER => true, CURLOPT_FOLLOWLOCATION => true, CURLOPT_COOKIEJAR => $jar, CURLOPT_COOKIEFILE => $jar]);
    $post === null || curl_setopt($c, CURLOPT_POSTFIELDS, http_build_query($post));
    $said = (string) curl_exec($c);
    // Written now: the next call reads the file.
    curl_setopt($c, CURLOPT_COOKIELIST, 'FLUSH');
    return [curl_getinfo($c, CURLINFO_RESPONSE_CODE), $said];
};
$sign = function (string $password) use ($call, $app): string {
    preg_match('/name="logintoken" value="([^"]+)"/', $call('login/index.php')[1], $token) || xpanel_stop('no sign-in form');
    return $call('login/index.php', ['username' => $app['adminName'], 'password' => $password, 'logintoken' => $token[1]])[1];
};
str_contains($sign('wrong-' . $app['adminPassword']), 'login/logout.php') && xpanel_stop('a wrong password was accepted');
str_contains($sign($app['adminPassword']), 'login/logout.php') || xpanel_stop('no sign-in with the given password');
[$status, $said] = $call('admin/search.php');
$status === 200 && str_contains($said, 'admin/settings.php') || xpanel_stop("the administration answered $status");

define('CLI_SCRIPT', true);
require $app['folder'] . '/config.php';
global $CFG, $DB;
$run = function (string $words, int $most = 0) use ($app): void {
    exec(escapeshellarg($app['php']) . ' -d max_input_vars=5000 ' . escapeshellarg("{$app['folder']}/admin/cli") . "/$words 2>&1", $said, $code);
    $code <= $most || xpanel_stop("$words ended with $code: " . substr(implode("\n", $said), -1500));
};
$own = "$CFG->dirroot/local/kept";
if ($app['proof'] === 'write') {
    require_once $CFG->dirroot . '/course/lib.php';
    \core\session\manager::set_user(get_admin());
    $made = create_course((object) ['fullname' => 'Kept', 'shortname' => 'kept', 'category' => 1, 'summary' => 'kept words', 'summaryformat' => FORMAT_HTML]);
    get_file_storage()->create_file_from_string([
        'contextid' => context_course::instance($made->id)->id, 'component' => 'course', 'filearea' => 'summary',
        'itemid' => 0, 'filepath' => '/', 'filename' => 'kept.txt',
    ], 'kept file');
    // A plugin of the person's own, which an update must carry over.
    mkdir("$own/lang/en", 0755, true);
    file_put_contents("$own/version.php", "<?php\ndefined('MOODLE_INTERNAL') || die();\n\$plugin->component = 'local_kept';\n\$plugin->version = 2026010100;\n");
    file_put_contents("$own/lang/en/local_kept.php", "<?php\n\$string['pluginname'] = 'Kept';\n");
    $run('upgrade.php --non-interactive');
}
$course = $DB->get_record('course', ['shortname' => 'kept']) ?: xpanel_stop('the course is not in the database');
[$status, $said] = $call("course/view.php?id=$course->id");
$status === 200 && str_contains($said, 'Kept') || xpanel_stop("the course answered $status");
[$status, $said] = $call('pluginfile.php/' . context_course::instance($course->id)->id . '/course/summary/kept.txt');
[$status, $said] === [200, 'kept file'] || xpanel_stop("the file answered $status: " . substr($said, 0, 300));
is_file("$own/version.php") && get_config('local_kept', 'version') || xpanel_stop('the added plugin is not there');
// The scheduled job, then Moodle's own report on the state of the site: 2 is an error, 1 a warning, and
// it warns here because no crontab runs the job every minute.
$run('cron.php --keep-alive=0');
$run('checks.php', 1);
unlink($jar);
