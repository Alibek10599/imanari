imanari "0.1";

app chores {
  targets = [web];

  identity development {
    mode = local_dev;
  }

  entity Chore {
    owner_field = owner;

    field title {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    field done {
      type = Bool;
      default = false;
    }

    field reminded {
      type = Bool;
      default = false;
    }

    field owner {
      type = UUID;
    }
  }

  entity Reminder {
    owner_field = owner;

    field chore {
      type = UUID;
    }

    field title {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    field owner {
      type = UUID;
    }
  }

  action add_chore {
    kind = insert;
    entity = Chore;
    access = signed_in;

    input title {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    set = {
      title: @input.title,
      owner: @actor.id,
    };
  }

  action finish {
    kind = update;
    entity = Chore;
    access = signed_in;

    input id {
      type = UUID;
    }

    input revision {
      type = Int;
    }

    id = @input.id;
    expected_revision = @input.revision;
    set = { done: true };
  }

  action remind {
    kind = update;
    entity = Chore;
    access = signed_in;

    input id {
      type = UUID;
    }

    input revision {
      type = Int;
    }

    require not_done {
      check = !@record.done;
      message = "This chore is already done.";
    }

    id = @input.id;
    expected_revision = @input.revision;
    set = { reminded: true };
  }

  action log_reminder {
    kind = insert;
    entity = Reminder;
    access = signed_in;

    input chore {
      type = UUID;
    }

    input title {
      type = Text;
      min_length = 1;
      max_length = 80;
    }

    set = {
      chore: @input.chore,
      title: @input.title,
      owner: @actor.id,
    };
  }

  action list_chores {
    kind = list;
    entity = Chore;
    access = signed_in;
  }

  action list_reminders {
    kind = list;
    entity = Reminder;
    access = signed_in;
  }

  workflow remind_later {
    on = add_chore;
    keep_finished_days = 30;

    step pause {
      wait_seconds = 3600;
    }

    step flag {
      run = remind;
      arguments = {
        id: @event.id,
        revision: @event.revision,
      };
    }

    step log {
      run = log_reminder;
      arguments = {
        chore: @event.id,
        title: @event.title,
      };
    }
  }

  screen chores {
    route = "/";
    title = "Chores";
    query = list_chores;

    form new_chore {
      submit = add_chore;

      input title {
        label = "Chore";
        placeholder = "Water the plants";
      }
    }

    list all {
      source = @query.items;
      fields = [title, done, reminded];

      button done {
        label = "Done";
        action = finish;
        arguments = {
          id: @item.id,
          revision: @item.revision,
        };
      }
    }
  }

  runtime local {
    bind = "127.0.0.1";
    port = 7336;
    database = ".nari/app.db";
    request_limit_bytes = 65536;
    request_timeout_ms = 5000;
  }

  recovery backend_process {
    target = backend;
    max_restarts = 3;
    window_seconds = 60;
    backoff_ms = [100, 500, 2000];
    after_exhaustion = stop;
  }

  repair local_candidate {
    mode = isolated;
    max_attempts = 0;
    editable_actions = [];
    automatic_release = false;
  }
}
