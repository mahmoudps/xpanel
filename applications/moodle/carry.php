<?php
// Plugins people added live among the shipped ones, so they go over to the new files. Moodle itself
// knows which ones it did not ship; the upgrade then stops if one of them does not fit the new version.
define('CLI_SCRIPT', true);
define('CACHE_DISABLE_ALL', true);
define('IGNORE_COMPONENT_CACHE', true);
require $app['folder'] . '/config.php';
$added = [];
foreach (core_plugin_manager::instance()->get_plugins() as $plugins) {
    foreach ($plugins as $plugin) {
        if ($plugin->source === core_plugin_manager::PLUGIN_SOURCE_EXTENSION && $plugin->get_dir() !== '') {
            $added[] = '/public' . $plugin->get_dir();
        }
    }
}
// Sorted, a plugin comes before the plugins inside it, which go with it.
sort($added);
foreach ($added as $path) {
    if (is_dir($app['folder'] . $path) && !file_exists($app['new'] . $path)) {
        xpanel_move($app['folder'] . $path, $app['new'] . $path);
    }
}
