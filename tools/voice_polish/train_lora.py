#!/usr/bin/env python3
"""Train Qwen2.5-0.5B-Instruct LoRA adapter for Chinese voice polishing on Apple Silicon MPS."""
import argparse
import json
import math
import random
import sys
import time
from pathlib import Path

import torch
from peft import LoraConfig, get_peft_model
from torch.utils.data import DataLoader, Dataset
from transformers import AutoModelForCausalLM, AutoTokenizer, get_cosine_schedule_with_warmup

sys.path.insert(0, str(Path(__file__).resolve().parent))
from common import LORA_SYSTEM_PROMPT, build_lora_prompt


class VoicePolishDataset(Dataset):
    def __init__(self, path: Path, tokenizer, max_len: int = 384):
        self.samples: list[dict[str, list[int]]] = []
        skipped_long = 0
        verified_prompt = False

        with path.open("r", encoding="utf-8") as f:
            for line in f:
                row = json.loads(line)
                inp = row["input"]
                out = row["output"]

                messages = [
                    {"role": "system", "content": LORA_SYSTEM_PROMPT},
                    {"role": "user", "content": f"待整理文本：{inp}"},
                ]
                prompt_text = tokenizer.apply_chat_template(
                    messages, tokenize=False, add_generation_prompt=True
                )
                if not verified_prompt:
                    expected = build_lora_prompt(inp)
                    assert prompt_text == expected, (
                        f"Prompt mismatch!\napply_chat_template:\n{prompt_text!r}\n"
                        f"Swift buildPrompt:\n{expected!r}"
                    )
                    verified_prompt = True

                prompt_ids = tokenizer.encode(prompt_text, add_special_tokens=False)
                # Assistant completion ends with <|im_end|> (and optional \n? No, stop at <|im_end|>!)
                answer_ids = tokenizer.encode(out + "<|im_end|>", add_special_tokens=False)
                input_ids = prompt_ids + answer_ids
                if len(input_ids) > max_len:
                    skipped_long += 1
                    continue
                labels = [-100] * len(prompt_ids) + answer_ids
                self.samples.append({"input_ids": input_ids, "labels": labels})

        print(
            f"[dataset] {path.name}: {len(self.samples)} samples (skipped_long={skipped_long}, byte_verified={verified_prompt})",
            flush=True,
        )

    def __len__(self):
        return len(self.samples)

    def __getitem__(self, idx):
        return self.samples[idx]


def make_collate(pad_id: int, pad_multiple: int = 32):
    def collate(batch):
        raw_max = max(len(x["input_ids"]) for x in batch)
        # Align to multiple of 32 so MPS reuses compiled Metal graphs/buffers instead of thrashing
        max_l = ((raw_max + pad_multiple - 1) // pad_multiple) * pad_multiple
        input_ids = []
        attention_mask = []
        labels = []
        for x in batch:
            pad_n = max_l - len(x["input_ids"])
            input_ids.append(x["input_ids"] + [pad_id] * pad_n)
            attention_mask.append([1] * len(x["input_ids"]) + [0] * pad_n)
            labels.append(x["labels"] + [-100] * pad_n)
        return {
            "input_ids": torch.tensor(input_ids, dtype=torch.long),
            "attention_mask": torch.tensor(attention_mask, dtype=torch.long),
            "labels": torch.tensor(labels, dtype=torch.long),
        }

    return collate


@torch.no_grad()
def evaluate(model, loader, device) -> float:
    model.eval()
    total_loss = 0.0
    total_batches = 0
    for batch in loader:
        batch = {k: v.to(device) for k, v in batch.items()}
        out = model(**batch)
        total_loss += float(out.loss.item())
        total_batches += 1
    model.train()
    return total_loss / max(1, total_batches)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base-model", required=True)
    ap.add_argument("--train-jsonl", required=True)
    ap.add_argument("--val-jsonl", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--r", type=int, default=16)
    ap.add_argument("--alpha", type=int, default=32)
    ap.add_argument("--dropout", type=float, default=0.05)
    ap.add_argument("--lr", type=float, default=2e-4)
    ap.add_argument("--epochs", type=int, default=2)
    ap.add_argument("--batch-size", type=int, default=8)
    ap.add_argument("--grad-accum", type=int, default=2)
    ap.add_argument("--max-len", type=int, default=448)
    ap.add_argument("--eval-every", type=int, default=100)
    ap.add_argument("--save-every-epoch", action="store_true")
    ap.add_argument("--seed", type=int, default=42)
    args = ap.parse_args()

    random.seed(args.seed)
    torch.manual_seed(args.seed)
    device = torch.device("mps" if torch.backends.mps.is_available() else "cpu")
    print(f"[train_lora] device={device} r={args.r} alpha={args.alpha} lr={args.lr} epochs={args.epochs}", flush=True)

    tokenizer = AutoTokenizer.from_pretrained(args.base_model, trust_remote_code=False)
    if tokenizer.pad_token_id is None:
        tokenizer.pad_token_id = tokenizer.eos_token_id

    train_ds = VoicePolishDataset(Path(args.train_jsonl), tokenizer, max_len=args.max_len)
    val_ds = VoicePolishDataset(Path(args.val_jsonl), tokenizer, max_len=args.max_len)

    collate = make_collate(tokenizer.pad_token_id)
    train_loader = DataLoader(train_ds, batch_size=args.batch_size, shuffle=True, collate_fn=collate)
    val_loader = DataLoader(val_ds, batch_size=args.batch_size, shuffle=False, collate_fn=collate)

    t0 = time.time()
    base = AutoModelForCausalLM.from_pretrained(
        args.base_model,
        dtype=torch.float32,
        low_cpu_mem_usage=True,
    )
    base.config.use_cache = False

    lora_cfg = LoraConfig(
        r=args.r,
        lora_alpha=args.alpha,
        lora_dropout=args.dropout,
        bias="none",
        task_type="CAUSAL_LM",
        target_modules=["q_proj", "k_proj", "v_proj", "o_proj", "gate_proj", "up_proj", "down_proj"],
    )
    model = get_peft_model(base, lora_cfg)
    model.to(device)
    model.print_trainable_parameters()

    total_opt_steps = math.ceil(len(train_loader) / args.grad_accum) * args.epochs
    warmup_steps = max(1, int(total_opt_steps * 0.03))
    optimizer = torch.optim.AdamW(model.parameters(), lr=args.lr, weight_decay=0.01)
    scheduler = get_cosine_schedule_with_warmup(optimizer, warmup_steps, total_opt_steps)

    init_val = evaluate(model, val_loader, device)
    print(f"[train_lora] step=0/{total_opt_steps} init_val_loss={init_val:.4f} (setup {time.time() - t0:.1f}s)", flush=True)

    model.train()
    opt_step = 0
    running_loss = 0.0
    running_micro = 0
    optimizer.zero_grad()

    history = [{"step": 0, "val_loss": round(init_val, 4)}]
    best_val_loss = init_val
    best_val_step = 0
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    for epoch in range(1, args.epochs + 1):
        for micro_idx, batch in enumerate(train_loader, start=1):
            batch = {k: v.to(device) for k, v in batch.items()}
            out = model(**batch)
            loss = out.loss / args.grad_accum
            loss.backward()
            running_loss += float(out.loss.item())
            running_micro += 1

            is_step = (micro_idx % args.grad_accum == 0) or (micro_idx == len(train_loader))
            if is_step:
                torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
                optimizer.step()
                scheduler.step()
                optimizer.zero_grad()
                opt_step += 1

                if device.type == "mps" and opt_step % 25 == 0:
                    torch.mps.empty_cache()

                if opt_step % args.eval_every == 0 or opt_step == total_opt_steps:
                    avg_train = running_loss / max(1, running_micro)
                    val_loss = evaluate(model, val_loader, device)
                    if device.type == "mps":
                        torch.mps.empty_cache()
                    lr_now = scheduler.get_last_lr()[0]
                    print(
                        f"[train_lora] epoch={epoch} step={opt_step}/{total_opt_steps} "
                        f"train_loss={avg_train:.4f} val_loss={val_loss:.4f} lr={lr_now:.2e} "
                        f"elapsed={time.time() - t0:.1f}s",
                        flush=True,
                    )
                    history.append(
                        {"step": opt_step, "train_loss": round(avg_train, 4), "val_loss": round(val_loss, 4)}
                    )
                    if val_loss < best_val_loss:
                        best_val_loss = val_loss
                        best_val_step = opt_step
                        best_dir = out_dir / "best_val"
                        best_dir.mkdir(parents=True, exist_ok=True)
                        model.save_pretrained(best_dir)
                        print(f"[train_lora] new best_val={best_val_loss:.4f} at step={best_val_step} -> {best_dir}", flush=True)
                    running_loss = 0.0
                    running_micro = 0
                elif opt_step % 25 == 0:
                    avg_train = running_loss / max(1, running_micro)
                    print(
                        f"[train_lora] epoch={epoch} step={opt_step}/{total_opt_steps} "
                        f"train_loss={avg_train:.4f} elapsed={time.time() - t0:.1f}s",
                        flush=True,
                    )

        if args.save_every_epoch:
            ep_dir = Path(args.out_dir) / f"epoch_{epoch}"
            ep_dir.mkdir(parents=True, exist_ok=True)
            model.save_pretrained(ep_dir)
            print(f"[train_lora] saved epoch {epoch} checkpoint to {ep_dir}", flush=True)

    model.save_pretrained(out_dir)
    (out_dir / "train_history.json").write_text(
        json.dumps(
            {"best_val_loss": round(best_val_loss, 4), "best_val_step": best_val_step, "history": history},
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    print(f"[train_lora] saved PEFT adapter to {out_dir} (best_val={best_val_loss:.4f}@step{best_val_step}) in {time.time() - t0:.1f}s", flush=True)


if __name__ == "__main__":
    main()
