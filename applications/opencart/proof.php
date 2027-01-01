<?php
// Over HTTP, as a person would: sign in to the administration, write a page, and read it in the shop.
$jar = tempnam(sys_get_temp_dir(), 'proof');
$call = function (string $path, ?array $post = null, int $expected = 200) use ($jar): string {
    $c = curl_init("http://shop.test/$path");
    curl_setopt_array($c, [CURLOPT_RETURNTRANSFER => true, CURLOPT_COOKIEJAR => $jar, CURLOPT_COOKIEFILE => $jar, CURLOPT_USERAGENT => 'proof']);
    $post === null || curl_setopt($c, CURLOPT_POSTFIELDS, http_build_query($post));
    $said = curl_exec($c);
    $status = curl_getinfo($c, CURLINFO_RESPONSE_CODE);
    // Written now: the next call reads the file.
    curl_setopt($c, CURLOPT_COOKIELIST, 'FLUSH');
    $status === $expected || xpanel_stop("$path answered $status, not $expected: " . substr($said, 0, 300));
    return $said;
};
$sign = function (string $password) use ($call, $app): array {
    preg_match('/login_token=([0-9A-Za-z]+)/', $call('manage/index.php?route=common/login'), $token) || xpanel_stop('no sign-in form');
    return json_decode($call("manage/index.php?route=common/login.login&login_token=$token[1]", ['username' => $app['adminName'], 'password' => $password]), true) ?? [];
};
isset($sign('wrong-' . $app['adminPassword'])['error']) || xpanel_stop('a wrong password was not refused');
$signed = $sign($app['adminPassword']);
preg_match('/user_token=([0-9A-Za-z]+)/', $signed['redirect'] ?? '', $token) || xpanel_stop('no sign-in: ' . json_encode($signed));
str_contains($call("manage/index.php?route=common/dashboard&user_token=$token[1]"), 'route=common/logout') || xpanel_stop('no dashboard after the sign-in');
// OpenCart's own list of what is still to be secured after an installation.
$open = trim($call("manage/index.php?route=common/security.list&user_token=$token[1]"));
$open === '' || xpanel_stop('OpenCart still asks to secure: ' . trim(strip_tags($open)));
foreach (['install/index.php', 'admin/index.php', 'system/storage/'] as $path) {
    $call($path, null, 404);
}
$kept = $app['data'] . '/storage/download/kept.txt';
if ($app['proof'] === 'write') {
    $made = json_decode($call("manage/index.php?route=catalog/information.save&user_token=$token[1]", [
        'information_id' => 0, 'sort_order' => 1, 'status' => 1, 'information_store' => [0],
        'information_description' => [1 => ['title' => 'Kept', 'description' => 'kept words', 'meta_title' => 'Kept', 'meta_description' => '', 'meta_keyword' => '']],
    ]), true);
    isset($made['information_id']) || xpanel_stop('no page: ' . json_encode($made));
    file_put_contents($app['data'] . '/kept-id', $made['information_id']);
    file_put_contents('image/catalog/kept.svg', '<svg xmlns="http://www.w3.org/2000/svg"/>');
    file_put_contents($kept, 'kept');
}
$page = $call('index.php?route=information/information&language=en-gb&information_id=' . file_get_contents($app['data'] . '/kept-id'));
str_contains($page, 'kept words') || xpanel_stop('the page is not there');
str_contains($page, htmlspecialchars($app['title'], ENT_COMPAT)) || xpanel_stop('the shop does not carry its title');
str_contains($call('image/catalog/kept.svg'), '<svg') || xpanel_stop('the picture is not there');
is_file($kept) || xpanel_stop('the file is not there');
// The scheduled job, from another folder and with nothing to say, as a crontab runs it.
exec('cd / && ' . escapeshellarg($app['php']) . ' ' . escapeshellarg($app['folder'] . '/run-cron.php') . ' 2>&1', $said, $code);
$code === 0 && $said === [] || xpanel_stop("the scheduled job ended with $code: " . substr(implode("\n", $said), 0, 600));
unlink($jar);
