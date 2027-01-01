<?php
// Still with the old files: what Joomla's own update asks for before a new main version.
is_file('configuration.php') || xpanel_stop('This Joomla has no configuration.php.');
define('_JEXEC', 1);
define('JPATH_BASE', $app['folder']);
require JPATH_BASE . '/includes/defines.php';
require JPATH_BASE . '/includes/framework.php';
$container = Joomla\CMS\Factory::getContainer();
$container->alias('session', 'session.cli')->alias(Joomla\Session\SessionInterface::class, 'session.cli');
Joomla\CMS\Factory::$application = $container->get(Joomla\Console\Application::class);

if ((int) $app['version'] > Joomla\CMS\Version::MAJOR_VERSION) {
    $db = $container->get(Joomla\Database\DatabaseInterface::class);
    $core = implode(',', array_map(intval(...), Joomla\CMS\Extension\ExtensionHelper::getCoreExtensionIds()));
    $added = $db->setQuery("SELECT COUNT(*) FROM #__extensions WHERE enabled = 1 AND type NOT IN ('package', 'language') AND extension_id NOT IN ($core)")->loadResult();
    $old = "FROM #__extensions WHERE type = 'plugin' AND folder = 'behaviour' AND element = 'compat' AND enabled = 1";
    if ($added && $db->setQuery("SELECT COUNT(*) $old")->loadResult()) {
        xpanel_stop("This site has extensions that were added to Joomla, and Joomla {$app['version']} may not run them. In its administration open "
            . 'System, then Joomla under Update, and see that each one is ready for the new version. Then switch off the plugin '
            . '"Behaviour - Backward Compatibility", look at the site, and update again.');
    }
    $db->setQuery(str_replace('FROM #__extensions WHERE', 'UPDATE #__extensions SET enabled = 0 WHERE', $old))->execute();
}
xpanel_remove($app['new'] . '/installation');
