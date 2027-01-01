;; -*- lexical-binding: t; -*-

(autoload 'gptel-make-openai "gptel-openai")
(autoload 'gptel-make-deepseek "gptel-openai-extras")
(autoload 'gptel-make-gemini "gptel-gemini")

(defvar b/llm-runner-proxy nil
  "HTTP proxy through which curl reaches llm-runner on the guest tailnet,
such as \"http://127.0.0.1:1055\"; nil: directly.")

(use-package gptel
  :ensure nil
  :defer t
  :commands (gptel-make-openai)
  :config

  (gptel-make-openai "llm-runner"
    :stream t
    :protocol "https"
    :host "llm-runner.sl.binarin.info"
    :curl-args (and b/llm-runner-proxy (list "--proxy" b/llm-runner-proxy))
    ;; swan-lake: nix eval .#incusGuests.llm-runner.config.swanLake.llamaSwap.configurations --apply builtins.attrNames
    :models '(qwen3.5-9b))

  (gptel-make-gemini "Gemini"
    :key 'gptel-api-key-from-auth-source
    :stream t)

  (setf gptel-backend (gptel-make-deepseek "DeepSeek"
                        :stream t
                        :key 'gptel-api-key-from-auth-source
                        :models '(deepseek-v4-pro deepseek-v4-flash))
        gptel-model 'deepseek-v4-pro)
  (setf gptel-default-mode 'org-mode)
  (add-hook 'gptel-mode-hook 'gptel-highlight-mode))

(provide 'b-gptel)
