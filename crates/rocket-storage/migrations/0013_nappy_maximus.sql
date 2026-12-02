CREATE TABLE `agent_runs` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`task_id` integer NOT NULL,
	`pane_id` integer,
	`status` text DEFAULT 'running' NOT NULL,
	`logs` text DEFAULT '' NOT NULL,
	`started_at` integer NOT NULL,
	`finished_at` integer,
	FOREIGN KEY (`task_id`) REFERENCES `tasks`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`pane_id`) REFERENCES `panes`(`id`) ON UPDATE no action ON DELETE set null
);
--> statement-breakpoint
CREATE TABLE `task_edges` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`from_task_id` integer NOT NULL,
	`to_task_id` integer NOT NULL,
	`edge_type` text DEFAULT 'blocks' NOT NULL,
	`created_at` integer NOT NULL,
	FOREIGN KEY (`from_task_id`) REFERENCES `tasks`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`to_task_id`) REFERENCES `tasks`(`id`) ON UPDATE no action ON DELETE cascade
);
--> statement-breakpoint
CREATE TABLE `tasks` (
	`id` integer PRIMARY KEY AUTOINCREMENT NOT NULL,
	`project_id` integer NOT NULL,
	`title` text NOT NULL,
	`description` text DEFAULT '' NOT NULL,
	`status` text DEFAULT 'pending' NOT NULL,
	`role` text DEFAULT 'coder' NOT NULL,
	`assigned_pane_id` integer,
	`mode` text DEFAULT 'autonomous' NOT NULL,
	`blast_radius` text DEFAULT 'isolated' NOT NULL,
	`confidence` real DEFAULT 0.85 NOT NULL,
	`options` text DEFAULT '[]' NOT NULL,
	`selected_option` integer,
	`requires_approval` integer DEFAULT false NOT NULL,
	`approved_by` text,
	`output_summary` text,
	`created_at` integer NOT NULL,
	`updated_at` integer NOT NULL,
	FOREIGN KEY (`project_id`) REFERENCES `projects`(`id`) ON UPDATE no action ON DELETE cascade,
	FOREIGN KEY (`assigned_pane_id`) REFERENCES `panes`(`id`) ON UPDATE no action ON DELETE set null
);
