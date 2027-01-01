<?php
// What update.php of Drupal does, without a browser: the checks, the steps of the tables, the steps after them.
use Drupal\Core\Extension\Requirement\RequirementSeverity;
use Drupal\Core\Update\DatabaseUpdate;
use Drupal\Core\Update\UpdateKernel;
use Symfony\Component\HttpFoundation\Request;

$loader = require 'autoload.php';
$request = Request::create($app['url'] . '/update.php');
$kernel = UpdateKernel::createFromRequest($request, $loader, 'prod', false);
$kernel->boot();
$kernel->getContainer()->get('request_stack')->push($request);
$kernel->preHandle($request);
require_once 'core/includes/install.inc';
require_once 'core/includes/update.inc';
drupal_load_updates();

$update = Drupal::service(DatabaseUpdate::class);
foreach ($update->getRequirements() as $name => $need) {
    if (($need['severity'] ?? null) === RequirementSeverity::Error) {
        $words = array_filter([$need['title'] ?? $name, $need['value'] ?? '', $need['description'] ?? ''], fn ($part) => is_string($part) || $part instanceof Stringable);
        xpanel_stop('Drupal cannot be updated: ' . strip_tags(implode(': ', $words)));
    }
}
$closed = Drupal::state()->get('system.maintenance_mode', false);
Drupal::state()->set('system.maintenance_mode', true);

/** One step, which may ask to be called again until it has finished. */
$run = function (callable $step): void {
    $context = ['sandbox' => [], 'results' => []];
    do {
        $context['finished'] = 1;
        $step($context);
        if (!empty($context['results']['#abort'])) {
            array_walk_recursive($context['results'], function ($value, $key) use (&$said) {
                $key === 'query' && $said = strip_tags((string) $value);
            });
            xpanel_stop('Drupal could not finish the step ' . implode(', ', $context['results']['#abort']) . ': ' . $said);
        }
    } while ($context['finished'] < 1);
};
$start = [];
foreach (update_get_update_list() as $module => $found) {
    isset($found['warning']) && xpanel_stop(strip_tags($found['warning']));
    isset($found['start']) && $start[$module] = $found['start'];
}
$steps = update_resolve_dependencies($start);
foreach ($steps as $name => $step) {
    $step['allowed'] || xpanel_stop("The step $name of Drupal needs " . implode(', ', $step['missing_dependencies']) . ', which is not there.');
}
foreach ($steps as $step) {
    $run(function (&$context) use ($update, $step) {
        $update->doOne($step['module'], (int) $step['number'], [], $context);
    });
}
drupal_flush_all_caches();
foreach (Drupal::service('update.post_update_registry')->getPendingUpdateFunctions() as $name) {
    $run(function (&$context) use ($name) {
        update_invoke_post_update($name, $context);
    });
}
drupal_flush_all_caches();
Drupal::state()->set('system.maintenance_mode', $closed);
