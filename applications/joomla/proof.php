<?php
// Over HTTP, as a person would: sign in to the administration, write an article there, find it on the front page.
$jar = tempnam(sys_get_temp_dir(), 'proof');
$call = function (string $path, ?array $post = null) use ($jar): string {
    $c = curl_init("http://shop.test/$path");
    curl_setopt_array($c, [CURLOPT_RETURNTRANSFER => true, CURLOPT_FOLLOWLOCATION => true, CURLOPT_COOKIEJAR => $jar, CURLOPT_COOKIEFILE => $jar]);
    $post === null || curl_setopt($c, CURLOPT_POSTFIELDS, http_build_query($post));
    $said = curl_exec($c);
    curl_getinfo($c, CURLINFO_RESPONSE_CODE) === 200 || xpanel_stop("$path answered " . curl_getinfo($c, CURLINFO_RESPONSE_CODE) . ': ' . substr(strip_tags((string) $said), 0, 800));
    return $said;
};
$token = fn (string $page): string => preg_match('/"csrf\.token":"([0-9a-f]{32})"/', $page, $found) ? $found[1] : xpanel_stop('no token: ' . substr($page, 0, 800));
$form = $call('administrator/index.php');
str_contains($form, 'name="passwd"') || xpanel_stop('no sign-in form');
$home = $call('administrator/index.php', ['username' => $app['adminName'], 'passwd' => $app['adminPassword'], 'option' => 'com_login', 'task' => 'login', $token($form) => 1]);
!str_contains($home, 'name="passwd"') && str_contains($home, 'task=logout') || xpanel_stop('the administrator cannot sign in');
str_contains($home, htmlspecialchars($app['title'], ENT_COMPAT)) || xpanel_stop('the title is not ' . $app['title']);
if ($app['proof'] === 'write') {
    $edit = $call('administrator/index.php?option=com_content&task=article.add');
    $made = $call('administrator/index.php?option=com_content&layout=edit&id=0', ['task' => 'article.save', $token($edit) => 1, 'jform' => [
        'title' => 'Kept', 'articletext' => '<p>kept words</p>', 'catid' => 2, 'state' => 1, 'featured' => 1, 'access' => 1, 'language' => '*',
    ]]);
    str_contains($made, 'Article saved') || xpanel_stop('no article: ' . substr(strip_tags($made), 0, 2000));
    file_put_contents('images/kept.txt', 'kept');
}
str_contains($call('index.php'), 'kept words') || xpanel_stop('the article is not there');
$call('images/kept.txt') === 'kept' || xpanel_stop('the file is not there');
is_dir('installation') && xpanel_stop('the installation folder is there');
unlink($jar);
