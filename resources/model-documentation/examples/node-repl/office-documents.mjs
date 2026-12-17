{
  const { join } = await import("node:path");
  const office = await nodeRepl.loaders.office();

  const docxPath = join(nodeRepl.cwd, "sky-cua-office-example.docx");
  await office.writeOffice(docxPath, {
    title: "Quarterly Update",
    markdown: "# Quarterly Update\n\n- Revenue grew **18%**\n- Launch on schedule\n\n| Region | Sales |\n| --- | --- |\n| NA | 420 |\n| EU | 310 |",
  });
  const docx = await office.readOffice(docxPath);

  const xlsxPath = join(nodeRepl.cwd, "sky-cua-office-example.xlsx");
  await office.writeOffice(xlsxPath, {
    data: {
      sheets: [{ name: "Sales", rows: [["Region", "Sales"], ["NA", 420], ["EU", 310]] }],
    },
  });
  const xlsx = await office.readOffice(xlsxPath);

  const pptxPath = join(nodeRepl.cwd, "sky-cua-office-example.pptx");
  await office.writeOffice(pptxPath, {
    markdown: "## Quarterly Update\n\n- Revenue grew 18%\n- Launch on schedule\n\n> **Notes:** Highlight EU momentum",
  });
  const pptx = await office.readOffice(pptxPath);

  nodeRepl.write(
    JSON.stringify({
      docxPath,
      docxChars: docx.chars,
      xlsxSheets: xlsx.sheets.map((sheet) => sheet.name),
      pptxSlides: pptx.slides.length,
    }),
  );
}
