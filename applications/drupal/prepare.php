<?php
// A site that Composer has added packages to must be updated with Composer: its vendor folder holds them.
$packages = fn (string $file): array => json_decode(file_get_contents($file), true)['require'] ?? [];
$added = array_keys(array_diff_key($packages('composer.json'), $packages($app['new'] . '/composer.json')));
$added && xpanel_stop('Composer has added packages to this site (' . implode(', ', $added) . '). Update it with Composer, so that they are updated too.');
// The release brings these two again; one that was changed here stays as it is.
foreach (['.htaccess' => 'htaccess', 'robots.txt' => 'robots.txt'] as $name => $original) {
    if (is_file($name) && file_get_contents($name) !== file_get_contents("core/assets/scaffold/files/$original")) {
        copy($name, $app['new'] . "/$name") || xpanel_stop("$name could not be kept.");
    }
}
