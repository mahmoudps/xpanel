<?php

/**
 * A stand-in for WiseCP: the base class a server module extends, as its documentation gives it.
 * `php wisecp.php FOLDER CALLS` runs `[[method, argument, …], …]` on one module and prints what each
 * answered, the log and the options of the service as they were saved.
 */

namespace {
    abstract class ServerModule
    {
        public array $lang = [];
        public array $server = [];
        public array $options = [];
        public array $user = ['email' => 'owner@shopco.example.com'];
        public array $saved = [];
        public array $logged = [];

        public function __construct(string $folder, array $given)
        {
            $this->lang = require "$folder/lang/" . ($given['language'] ?? 'en') . '.php';
            $this->server = $given['server'] ?? [];
            $this->options = $given['options'] ?? [];
            $this->define_server_info($this->server);
        }

        abstract protected function define_server_info(array $server = []): void;

        public function save_options(): void
        {
            $this->saved[] = $this->options;
        }

        public function save_log($action, $request, $response): void
        {
            $this->logged[] = [$action, $request, $response];
        }

        protected function encode_str(string $text): string
        {
            return 'sealed:' . base64_encode($text);
        }

        protected function decode_str(string $text): string
        {
            return base64_decode(substr($text, 7));
        }

        protected function account_claim(string $account): string
        {
            return "claim:$account";
        }
    }
}

namespace WISECP {
    [, $folder, $given] = $argv;
    $folder .= '/coremio/modules/Servers/Xpanel';
    require "$folder/Xpanel.php";
    $given = json_decode($given, true);
    $module = new Modules\Servers\Xpanel($folder, $given);
    $answers = [];
    foreach ($given['calls'] as $call) {
        $method = array_shift($call);
        try {
            $answers[] = $module->$method(...$call);
        } catch (\Exception $e) {
            $answers[] = ['error' => $e->getMessage()];
        }
    }
    echo json_encode([
        'answers' => $answers, 'log' => $module->logged, 'saved' => $module->saved, 'config' => require "$folder/config.php",
    ]);
}
