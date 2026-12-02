CREATE TABLE `policy_decisions` (
  `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
  `project_id` INTEGER NOT NULL REFERENCES `projects`(`id`) ON DELETE CASCADE,
  `context_key` TEXT NOT NULL,
  `arm_id` TEXT NOT NULL,
  `candidate_arms` TEXT NOT NULL DEFAULT '[]',
  `selected_by` TEXT NOT NULL DEFAULT 'bandit',
  `task_id` INTEGER,
  `run_id` INTEGER,
  `snapshot` TEXT,
  `created_at` INTEGER NOT NULL
);
--> statement-breakpoint
CREATE TABLE `policy_outcomes` (
  `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
  `project_id` INTEGER NOT NULL REFERENCES `projects`(`id`) ON DELETE CASCADE,
  `decision_id` INTEGER NOT NULL REFERENCES `policy_decisions`(`id`) ON DELETE CASCADE,
  `reward` REAL NOT NULL,
  `source` TEXT NOT NULL,
  `evidence` TEXT,
  `dedupe_key` TEXT NOT NULL,
  `created_at` INTEGER NOT NULL
);
--> statement-breakpoint
CREATE UNIQUE INDEX `policy_outcomes_dedupe_idx` ON `policy_outcomes` (`dedupe_key`);
--> statement-breakpoint
CREATE TABLE `policy_evaluations` (
  `id` INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
  `project_id` INTEGER NOT NULL REFERENCES `projects`(`id`) ON DELETE CASCADE,
  `algorithm_version` TEXT NOT NULL,
  `sample_count` INTEGER NOT NULL,
  `unevaluable_count` INTEGER NOT NULL,
  `bandit_reward` REAL NOT NULL,
  `fixed_reward` REAL NOT NULL,
  `delta` REAL NOT NULL,
  `improvement_pct` REAL NOT NULL,
  `beats_fixed_baseline` INTEGER NOT NULL DEFAULT false,
  `source` TEXT NOT NULL,
  `evidence` TEXT,
  `created_at` INTEGER NOT NULL
);
