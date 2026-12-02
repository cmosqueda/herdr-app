CREATE TABLE `policy_arms` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`project_id` integer NOT NULL,
	`context_key` text NOT NULL,
	`arm_id` text NOT NULL,
	`pulls` integer DEFAULT 0 NOT NULL,
	`total_reward` real DEFAULT 0 NOT NULL,
	`average_reward` real DEFAULT 0 NOT NULL,
	`updated_at` integer NOT NULL,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade
);
--> statement-breakpoint
CREATE UNIQUE INDEX `policy_arms_project_context_arm_idx` ON `policy_arms` (`project_id`,`context_key`,`arm_id`);--> statement-breakpoint
CREATE TABLE `sleep_cycles` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`project_id` integer NOT NULL,
	`pruned_links` integer DEFAULT 0 NOT NULL,
	`synthesized_notes` integer DEFAULT 0 NOT NULL,
	`consolidated_notes` integer DEFAULT 0 NOT NULL,
	`summary` text DEFAULT '' NOT NULL,
	`details` text DEFAULT '{}' NOT NULL,
	`created_at` integer NOT NULL,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade
);
